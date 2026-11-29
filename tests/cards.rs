//! The picture cards: drawn, valid PNG, a sensible size, and different for different numbers.

use regnerus::bot::png::{HomeCard, home_card};

fn sample(pnl: i64, live: bool) -> HomeCard {
    HomeCard { live, pnl_lamports: pnl, closed: 12, won: 8, following: 5, open: 2, candidates: 3, now: 1_764_417_873 }
}

#[test]
fn the_home_card_is_a_png_of_a_sensible_size() {
    let png = home_card(&sample(1_234_500_000, false)).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(png.len() > 5_000 && png.len() < 400_000, "{} bytes", png.len());
    if let Ok(dir) = std::env::var("CARD_PREVIEW_DIR") {
        std::fs::write(format!("{dir}/home_paper_up.png"), &png).unwrap();
        std::fs::write(format!("{dir}/home_live_down.png"), home_card(&sample(-420_000_000, true)).unwrap()).unwrap();
        std::fs::write(format!("{dir}/home_empty.png"), home_card(&HomeCard { closed: 0, won: 0, pnl_lamports: 0, ..sample(0, false) }).unwrap()).unwrap();
    }
}

#[test]
fn different_numbers_draw_different_cards() {
    assert_ne!(home_card(&sample(1, false)).unwrap(), home_card(&sample(-1, false)).unwrap());
    assert_ne!(home_card(&sample(1, false)).unwrap(), home_card(&sample(1, true)).unwrap());
}
