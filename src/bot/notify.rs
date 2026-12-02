//! Notifications paced to what Telegram takes, after mntin's `ui::notify`:
//! one queue and one worker per chat, a message at most every
//! `TELEGRAM_CHAT_INTERVAL` seconds, and a backlog merged into one message.
//!
//! Producers never wait: `notify` returns once the card is queued, with a
//! `Handle` that learns the message id when it is delivered. Until then the
//! queued card can be replaced in place, so a signal card that grows before
//! it leaves goes out once, already up to date.
//!
//! Where this differs from mntin: a merge stops before Telegram's length or
//! button limits, so every merged card keeps its own buttons and nothing is
//! cut to "and N more"; whatever does not fit is the next message.
//!
//! Alerts that ask for a decision (a possible wallet, an exchange to name,
//! a trail's result) go with `alert`: paced like the rest, never merged, so
//! each keeps its own message and its buttons are never mixed with another's.
//!
//! With `TELEGRAM_CHAT_INTERVAL=0` there is no queue: each card is sent as
//! it comes, as before.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::bot::telegram::{Card, TelegramCall, edit, send};

/// A worker with nothing to send for this long stands down.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Room left under Telegram's 4096 characters, as `fit` leaves.
const MAX_TEXT: usize = 3_900;
/// Telegram's buttons under one message.
const MAX_BUTTONS: usize = 100;

#[derive(Debug, Default)]
struct HandleState {
    message_id: Option<i64>,
    delivered: bool,
    failed: bool,
    merged: bool,
    item: Weak<Mutex<Item>>,
}

#[derive(Debug, Default)]
struct HandleInner {
    state: Mutex<HandleState>,
    done: Notify,
}

/// What became of one queued card. Clones share one state.
#[derive(Debug, Clone, Default)]
pub struct Handle(Arc<HandleInner>);

impl Handle {
    pub fn message_id(&self) -> Option<i64> {
        self.0.state.lock().message_id
    }

    pub fn delivered(&self) -> bool {
        self.0.state.lock().delivered
    }

    pub fn failed(&self) -> bool {
        self.0.state.lock().failed
    }

    /// Delivered inside one message with other cards: editing that message
    /// would erase them, so an update goes as a new card.
    pub fn merged(&self) -> bool {
        self.0.state.lock().merged
    }

    /// Puts `card` in place of the queued one. False once it has left.
    pub fn replace(&self, card: &Card) -> bool {
        let item = {
            let state = self.0.state.lock();
            if state.delivered { None } else { state.item.upgrade() }
        };
        match item {
            Some(item) => {
                item.lock().card = card.clone();
                true
            }
            None => false,
        }
    }

    /// Waits until the card was delivered or given up on; its message id.
    pub async fn wait(&self) -> Option<i64> {
        loop {
            let done = self.0.done.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            {
                let state = self.0.state.lock();
                if state.delivered {
                    return if state.failed { None } else { state.message_id };
                }
            }
            done.await;
        }
    }

    fn settle(&self, message_id: Option<i64>, merged: bool) {
        {
            let mut state = self.0.state.lock();
            state.failed = message_id.is_none();
            state.message_id = message_id;
            state.merged = merged;
            state.delivered = true;
        }
        self.0.done.notify_waiters();
    }

    fn fail(&self) {
        self.settle(None, false);
    }
}

/// One queued card: a send, or an edit of `edit_of`. `alone` is never merged.
#[derive(Debug)]
struct Item {
    card: Card,
    edit_of: Option<i64>,
    alone: bool,
    handle: Handle,
}

type ItemRef = Arc<Mutex<Item>>;

#[derive(Default)]
struct Queue {
    items: VecDeque<ItemRef>,
    /// Queued and not yet delivered, for `flush`.
    unfinished: usize,
}

#[derive(Default)]
struct Chat {
    queue: Mutex<Queue>,
    wake: Notify,
    idle: Notify,
    running: Mutex<bool>,
}

impl Chat {
    fn done(&self, n: usize) {
        let mut queue = self.queue.lock();
        queue.unfinished = queue.unfinished.saturating_sub(n);
        if queue.unfinished == 0 {
            self.idle.notify_waiters();
        }
    }
}

struct Inner {
    tg: Arc<dyn TelegramCall>,
    interval: Duration,
    max_merge: usize,
    max_queued: usize,
    chats: Mutex<HashMap<i64, Arc<Chat>>>,
}

/// The per-chat queues.
pub struct Notifier {
    inner: Arc<Inner>,
}

impl Notifier {
    pub fn new(tg: Arc<dyn TelegramCall>, interval_s: f64, max_merge: usize, max_queued: usize) -> Notifier {
        let interval = Duration::from_secs_f64(interval_s.max(0.0));
        Notifier { inner: Arc::new(Inner { tg, interval, max_merge: max_merge.max(1), max_queued: max_queued.max(1), chats: Mutex::new(HashMap::new()) }) }
    }

    fn queued(&self) -> bool {
        !self.inner.interval.is_zero()
    }

    /// Queues a card for a chat and returns at once (sends it at once when
    /// there is no queue).
    pub async fn notify(&self, chat: i64, card: &Card) -> Handle {
        let handle = Handle::default();
        if !self.queued() {
            let sent = send(self.inner.tg.as_ref(), chat, card).await;
            handle.settle(sent, false);
            return handle;
        }
        self.enqueue(chat, card.clone(), None, false, handle.clone());
        handle
    }

    /// Queues a card that goes as a message of its own: an alert with
    /// buttons that settle something. Paced like `notify`, never merged.
    pub async fn alert(&self, chat: i64, card: &Card) -> Handle {
        let handle = Handle::default();
        if !self.queued() {
            let sent = send(self.inner.tg.as_ref(), chat, card).await;
            handle.settle(sent, false);
            return handle;
        }
        self.enqueue(chat, card.clone(), None, true, handle.clone());
        handle
    }

    /// Queues a rewrite of a message already in the chat: paced like a send,
    /// never merged.
    pub async fn edit(&self, chat: i64, message_id: i64, card: &Card) -> Handle {
        let handle = Handle::default();
        if !self.queued() {
            let done = edit(self.inner.tg.as_ref(), chat, message_id, card).await;
            handle.settle(done.then_some(message_id), false);
            return handle;
        }
        self.enqueue(chat, card.clone(), Some(message_id), true, handle.clone());
        handle
    }

    fn enqueue(&self, chat_id: i64, card: Card, edit_of: Option<i64>, alone: bool, handle: Handle) {
        let item = Arc::new(Mutex::new(Item { card, edit_of, alone, handle: handle.clone() }));
        handle.0.state.lock().item = Arc::downgrade(&item);
        let chat = self.inner.chats.lock().entry(chat_id).or_default().clone();
        {
            let mut queue = chat.queue.lock();
            if queue.items.len() >= self.inner.max_queued
                && let Some(dropped) = queue.items.pop_front()
            {
                queue.unfinished = queue.unfinished.saturating_sub(1);
                dropped.lock().handle.fail();
                log::warn!("chat {chat_id}: {} notifications queued; the oldest was dropped", self.inner.max_queued);
            }
            queue.items.push_back(item);
            queue.unfinished += 1;
        }
        let start = {
            let mut running = chat.running.lock();
            !std::mem::replace(&mut *running, true)
        };
        if start {
            tokio::spawn(worker(self.inner.clone(), chat_id, chat.clone()));
        }
        chat.wake.notify_one();
    }

    /// Waits until everything queued has been delivered: shutdown and tests.
    pub async fn flush(&self) {
        let chats: Vec<Arc<Chat>> = self.inner.chats.lock().values().cloned().collect();
        for chat in chats {
            loop {
                let idle = chat.idle.notified();
                tokio::pin!(idle);
                idle.as_mut().enable();
                if chat.queue.lock().unfinished == 0 {
                    break;
                }
                idle.await;
            }
        }
    }
}

/// An edit or an alert: goes in a message of its own.
fn goes_alone(item: &ItemRef) -> bool {
    let item = item.lock();
    item.edit_of.is_some() || item.alone
}

/// One chat's worker: wait for a card, keep the pace, then take as many
/// queued sends as fit in one message; an edit or an alert goes alone.
async fn worker(inner: Arc<Inner>, chat_id: i64, chat: Arc<Chat>) {
    let mut last_sent: Option<Instant> = None;
    loop {
        let first = loop {
            if let Some(item) = chat.queue.lock().items.pop_front() {
                break Some(item);
            }
            if tokio::time::timeout(IDLE_TIMEOUT, chat.wake.notified()).await.is_err() {
                break None;
            }
        };
        let Some(first) = first else {
            // Stand down unless something slipped in; the next card starts a new worker.
            let mut running = chat.running.lock();
            if chat.queue.lock().items.is_empty() {
                *running = false;
                return;
            }
            continue;
        };
        // Pace first, take second: the wait is what lets a backlog become one message.
        if let Some(last) = last_sent {
            let wait = inner.interval.saturating_sub(last.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        let mut batch = vec![first];
        if !goes_alone(&batch[0]) {
            let (mut text, mut buttons) = {
                let card = &batch[0].lock().card;
                (card.text.chars().count(), card.buttons())
            };
            while batch.len() < inner.max_merge {
                let mut queue = chat.queue.lock();
                let Some(next) = queue.items.front() else { break };
                if goes_alone(next) {
                    break;
                }
                let (next_text, next_buttons) = {
                    let card = &next.lock().card;
                    (card.text.chars().count(), card.buttons())
                };
                if text + 2 + next_text > MAX_TEXT || buttons + next_buttons > MAX_BUTTONS {
                    break;
                }
                text += 2 + next_text;
                buttons += next_buttons;
                if let Some(next) = queue.items.pop_front() {
                    batch.push(next);
                }
            }
        }
        deliver(inner.tg.as_ref(), chat_id, &batch).await;
        last_sent = Some(Instant::now());
        chat.done(batch.len());
    }
}

/// Sends one batch as one message (cards joined by a blank line, every
/// card's buttons kept in order), or makes one edit.
async fn deliver(tg: &dyn TelegramCall, chat_id: i64, batch: &[ItemRef]) {
    let (edit_of, card, handle) = {
        let first = batch[0].lock();
        (first.edit_of, first.card.clone(), first.handle.clone())
    };
    if let Some(message_id) = edit_of {
        let done = edit(tg, chat_id, message_id, &card).await;
        handle.settle(done.then_some(message_id), false);
        return;
    }
    let mut texts = Vec::with_capacity(batch.len());
    let mut keyboard = Vec::new();
    let mut handles = Vec::with_capacity(batch.len());
    for item in batch {
        let item = item.lock();
        texts.push(item.card.text.clone());
        keyboard.extend(item.card.keyboard.iter().cloned());
        handles.push(item.handle.clone());
    }
    let card = Card { text: texts.join("\n\n"), keyboard, ephemeral: false };
    let sent = send(tg, chat_id, &card).await;
    if sent.is_none() {
        log::warn!("could not deliver {} notification(s) to chat {chat_id}", batch.len());
    }
    let merged = batch.len() > 1;
    for handle in handles {
        handle.settle(sent, merged);
    }
}
