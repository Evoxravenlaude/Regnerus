//! Exchange wallets on Solana, seeded into the label book as `cex_hot`.
//!
//! With these the deposit test names the exchange on its own: an address
//! whose money is swept to one of them is a deposit address at that
//! exchange, and nobody has to be asked. A withdrawal from one of them is
//! an exchange funding, not a person.
//!
//! The addresses are public facts, taken from Dune's community-kept
//! Spellbook table `cex_solana.addresses`
//! (github.com/duneanalytics/spellbook, `cex_solana_addresses.sql`, read
//! on 2026-12-10). A name is the exchange in one word and the wallet's
//! number in that table, because the exchange is the first word of a label:
//! "Gate.io 6" there is "Gate 6" here. Four of them were also seen in a
//! hand-traced case on the same day (Bybit 2, Gate 6, Bitget 1, MEXC 1).
//!
//! The table is not complete: an exchange opens new wallets, and smaller
//! exchanges are missing. An address swept to a wallet that is not here is
//! still caught by the service gate and held until someone names it; an
//! admin's `/label ADDRESS cex_hot NAME` adds to this list.

/// `(address, "Exchange N")`, by exchange.
pub const EXCHANGE_WALLETS: &[(&str, &str)] = &[
    ("6iVBAsquJRaLsXbojb18kqTW1d5iVLspVjCtsReZBKhY", "AscendEX 1"),
    ("EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm", "Backpack 1"),
    ("HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3", "Backpack 2"),
    ("JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN", "Backpack 3"),
    ("hntyVP6YFm1Hg25TN9WGLqM12b8TQmcknKrdu1oxWux", "Backpack 4"),
    ("jtojtomepa8beP8AuQc6eXt5FriJwfFMwQx2v2f9mCL", "Backpack 5"),
    ("mb1eu7TzEc71KxDpsmsKoucSSuuoGLv1drys1oP2jh6", "Backpack 6"),
    ("rndrizKT3MK1iimdxRdWabcF7Zg7AR5T4nud4EkHBof", "Backpack 7"),
    ("BbHG9GvPActFGogv3iNrpDAj4qpXr8t3jF16uGxXcKci", "Backpack 8"),
    ("43DbAvKxhXh1oSxkJSqGosNw3HpBnmsWiak6tB5wpecN", "Backpack 9"),
    ("5tzFkiKscXHK5ZXCGbXZxdw7gTjjD1mBwuoFbhUvuAi9", "Binance 1"),
    ("9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM", "Binance 2"),
    ("Amf2mf2Ciap5wYAEKDtGoQHfHPWaKbyFYhutMK46hTRF", "Binance 3"),
    ("2ojv9BAiHUrvsm9gxDe7fJSzbNZSJcxZvf8dqmWGHG8S", "Binance 4"),
    ("DRpbCBMxVnDK7maPM5tGv6MvB3v1sRMC86PZ8okm21hy", "Binance 5"),
    ("G9RCBaYb8aBRxoe8QBC2ucGrVqjuZFysRhY8d56cnNT1", "Binance 8"),
    ("HXsKP7wrBWaQ8T2Vtjry3Nj3oUgwYcqq9vrHDM12G664", "Binance 9"),
    ("Edbef6Xi35u6iYEmeGAFmThCZrgj6MxzYAgAmZFYPmFF", "Binance 17"),
    ("3gd3dqgtJ4jWfBfLYTX67DALFetjc5iS72sCgRhCkW2u", "Binance 18"),
    ("3yFwqXBfZY4jBVUafQ1YEXw189y2dN3V5KQq9uzBDy1E", "Binance 19"),
    ("6QJzieMYfp7yr3EdrePaQoG3Ghxs2wM98xSLRu8Xh56U", "Binance 20"),
    ("GBrURzmtWujJRTA3Bkvo7ZgWuZYLMMwPCwre7BejJXnK", "Binance 21"),
    ("6oCa9Tz8VXVp63WiFyruE5PD6yXz3pCsv6oGzUGvg9TP", "Binance 22"),
    ("GK35nWN6ZHSGZrRTf8kTQd8RkFCighChPEb41XwSFVAC", "Binance 23"),
    ("EPauhjQjjTBCpeBtszS3xGRASLpEJFM1cspSiFRXZa9Z", "Binance 24"),
    ("FxteHmLwG9nk1eL4pjNve3Eub2goGkkz6g6TbvdmW46a", "Bitfinex 9"),
    ("J4rzLDLhLWFpjSgCMCcxTU84bQ8AH5vhgjwq7SjYVk8Q", "Bitfinex 10"),
    ("FyJBKcfcEBzGN74uNxZ95GxnCxeuJJujQCELpPv14ZfN", "Bitfinex 11"),
    ("GnCRxKqUEPouYMvTb5nJMGrDB3VkTXZnDTaDuVZdnWA3", "Bitfinex 12"),
    ("A77HErqtfN1hLLpvZ9pCtu66FEtM8BveoaKbbMoZ4RiR", "Bitget 1"),
    ("E1EfU3iKUS16mB2vdgj6mi3ssV32dm2Pxh7W74XxKuYu", "Bitstamp 1"),
    ("ETZY5TjMKdV2KdHVmUNTN56pWhMc8TyjrXtQ7YexDCmG", "Bitstamp 2"),
    ("HBxZShcE86UMmF93KUM8eWJKqeEXi5cqWCLYLMMhqMYm", "Bitstamp 3"),
    ("i57ExrKB2i4mSgjSuq2xz617mQXmu33WG2WEYypmdvX", "Bitstamp 5"),
    ("42brAgAVNzMBP7aaktPvAmBSPEkehnFQejiZc53EpJFd", "Bybit 1"),
    ("AC5RDfQFmDS1deWZos921JfqscXdByf8BKHs5ACWjtW2", "Bybit 2"),
    ("28nYGHJyUVcVdxZtzKByBXEj127XnrUkrE3VaGuWj1ZU", "Ceffu 1"),
    ("5SDrsMNTYdhmApjfqYHDvjoW92f2S42vcc7zNDVcQ9Ej", "Ceffu 2"),
    ("BZ3kabSsMzbuJUguYxtmkRtzw7ACqw1DUMH8PcbvXiUr", "Ceffu 3"),
    ("H8sMJSCQxfKiFTCfDR3DUMLPwcRbM61LGFJ8N4dK3WjS", "Coinbase 1"),
    ("2AQdpHJ2JpcEgPiATUXjQxA8QmafFegfQwSLWSprPicm", "Coinbase 2"),
    ("GJRs4FwHtemZ5ZE9x3FNvJ8TMwitKTh21yxdRPqn7npE", "Coinbase 3"),
    ("3Nvb6UeEMVLf9DsehhqT8B5SNHrNLEpHdf42nXi9aLK8", "CoinDCX 2"),
    ("4E73T5Zubx3kPtheJ5DB6QMEaadMQowhUcdRV6f9rvVt", "CoinDCX 3"),
    ("5bjZPeHbdGUCduyY8i2dZkkgLWkG3u1P2sbt1Jb5kFxW", "CoinDCX 4"),
    ("6XuYJv4PyauP2WKdgd4fZYvjK7uBdVkEySoy89fXV9XT", "CoinDCX 5"),
    ("6fuHoq5Tr2j6dFTGWHmLUhVBUj8XvDBgdGGzgfSwe5DN", "CoinDCX 6"),
    ("6p8LxMvHUZtdiik28TQy483WaCaDGsAUFm3PKjpUpLB", "CoinDCX 7"),
    ("8W4u11KJYhmCY9rs2MCVHmMrgpeHLgsbkwAarbNvzr2Y", "CoinDCX 8"),
    ("8nFGjbJNdarBouEC856Qmhrm8fptuEUnZrpNKgougsLi", "CoinDCX 9"),
    ("8zSWFy8wvHEuFJ7CZ81wy2wn4fPaju6jc6tbtbv5x9f8", "CoinDCX 10"),
    ("92qQCjprXoJ5GYji5it8PJTneBFxzSJ6mYosQWxYKxx4", "CoinDCX 11"),
    ("9buzBcTujdQLyf1XkyLaSrGNbkyNxg8qML3bpKWCz9P6", "CoinDCX 12"),
    ("AjCHG7CYJST379Eh7xLqhRaUyBzurFKjsX7z8DTrfGZp", "CoinDCX 13"),
    ("Bq6NnW55ToJrAM7NxUYDmSMbKKCQ6f742ZemLiypqjzY", "CoinDCX 14"),
    ("EUXVDPCwXe9sJt3VucYfveB1kk5piSWJqhWQEsFtE2CR", "CoinDCX 15"),
    ("EhZLSqyWrazhqR5bmyyEfFRa3ycWu9KPgQgQ7G1R9zC9", "CoinDCX 16"),
    ("HwgxMWxaq5cDbdVmoH24Gy8F9m9DkU7Mwgdbgh4mh2m7", "CoinDCX 17"),
    ("7SRyi7urg28j1XtioKbcJLtkL9Pqu39Y4CTAXwmu2Hts", "CoinList 1"),
    ("4DgunMfBb19GaMZ1Z48oqcymZ4eBA4v5SUdRnapzj66G", "Coinsquare 2"),
    ("6FEVkH17P9y8Q9aCkDdPcMDjvj7SVxrTETaYEm8f51Jy", "Crypto.com 1"),
    ("AobVSwdW9BbpMdJvTqeCN4hPAmh4rHm7vwLnQ5ATSyrS", "Crypto.com 2"),
    ("6b4aypBhH337qSzzkbeoHWzTLt4DjG2aG8GkrrTQJfQA", "FTX 1"),
    ("6wEMcwrcF5AP9jpHWQcPxHXciWA2g217Qq81CTWjbgBw", "FTX 2"),
    ("9uyDy9VDBw4K7xoSkhmCAm8NAFCwu4pkF6JeHUCtVKcX", "FTX 3"),
    ("6ZRCB7AAqGre6c72PRz3MHLC73VMYvJ8bi9KHf1HFpNk", "FTX 4"),
    ("JBpj7yp4Afvb71TmanVwJZXGeX4kqbGFvjCFCRo3EbTM", "FTX-US 1"),
    ("CLNEVwuSAiGsvPtE74yLhda4beNfd8qfZXVKkUcAJZDL", "Gate 1"),
    ("u6PJ8DtQuPFnfmwHbGFULQ4u4EgjDiyYKjVEsynXq2w", "Gate 6"),
    ("HiRpdAZifEsZGdzQ5Xo5wcnaH3D2Jj9SoNsUzcYNK78J", "Gate 7"),
    ("5bJcc9eb2XE7mqcET2xDuAdMGuXWybb4YPmAHLjKLhQG", "HTX 1"),
    ("88xTWZMeKfiTgbfEmPLdsUCQcZinwUfk25EBQZ21XMAZ", "HTX 2"),
    ("8NBEbxLknGv5aRYefFrW2qFXoDZyi9fSHJNiJRvEcMBE", "HTX 3"),
    ("BY4StcU9Y2BpgH8quZzorg31EGE4L1rjomN8FNsCBEcx", "HTX 4"),
    ("FWznbcNXWQuHTawe9RxvQ2LdCENssh12dsznf4RiouN5", "Kraken 1"),
    ("krakeNd6ednDPEXxHAmoBs1qKVM8kLg79PvWF2mhXV1", "Kraken 2"),
    ("57vSaRTqN9iXaemgh4AoDsZ63mcaoshfMK8NP3Z5QNbs", "KuCoin 1"),
    ("BmFdpraQhkiDQE6SnfG5omcA1VwzqfXrwtNYBwWTymy6", "KuCoin 2"),
    ("HVh6wHNBAsG3pq1Bj5oCzRjoWKVogEDHwUHkRz3ekFgt", "KuCoin 3"),
    ("EkUy8BB574iEVAQE9dywEiMhp9f2mFBuFu6TBKAkQxFY", "KuCoin 5"),
    ("51AASorYCLPcUHnuQQaau6DfsfFRixzh4HsoQwsc5Ara", "LAToken 2"),
    ("ASTyfSima4LLAdDgoFGkgqoKowG1LZFDr9fAQrg7iaJZ", "MEXC 1"),
    ("6Attw9NcFspCAreufvQ3mW8aqXEk6MDceeoC8obw45cJ", "OKX 3"),
    ("6NnzUC7mrM7ZgKdcMq1jPAdqh9TMgdsaVR1DNq6kce3A", "OKX 4"),
    ("7CtzEcGeYpMfR1aEi1Gbt8GRHDPH9uDB6GNTsBABqSmo", "OKX 5"),
    ("7fGw3UURsxk1szQ4buxQyEkiF4P6z7vx7sN1MHEguTJg", "OKX 6"),
    ("7o9ukGhWvc71yYcjinKnrxMn2kFMyQD1iCG3romrzg7r", "OKX 7"),
    ("8dUc88Nss8uhqzzFvUQhepkwZaVrfzpoCfKjCXGkdzAG", "OKX 8"),
    ("945SJTwsBSqwEEgtKMnhcLDnJowP6YpJUTEykMVK5k6q", "OKX 9"),
    ("9un5wqE3q4oCjyrDkwsdD48KteCJitQX5978Vh7KKxHo", "OKX 10"),
    ("APJmXrtC9TUAg5gcjbcsVUiVzeDv85xLZRLad1GiQTNE", "OKX 11"),
    ("BEaiMhcc4Kao7B4hoq6r9m8neUpfimUMwhzugKxtkZw6", "OKX 12"),
    ("BWZqi67kXsvf5crjd19Fb3gmf3DCipGE8eWWJT2YHDXQ", "OKX 14"),
    ("BhJrLQEyFyrcf1746pHATzAZQpC1uk3SJf2AHHK7LW3K", "OKX 15"),
    ("CE8joA143dBjsCFTeBxBs3kNGNU87WH6Q7GMMfxPzSr2", "OKX 16"),
    ("CGZAHxBannZzYK3rzVdG1e3uNjMxrmaXDhLEZxQBbueq", "OKX 17"),
    ("CeGyfZdtbjzC5FeVXCBdYE1v397yxxqYgmMcUwtouJUu", "OKX 18"),
    ("EBVigEhxvkWUwreG98kTh5FbZEjnXTXC5ANZtLz4YpHQ", "OKX 19"),
    ("FJS2rTjAQmFFRmVqtnkceGvLJrMwUPgCUfLjciuMYkSC", "OKX 20"),
    ("FefAbVt2EgXMGxeJb6sB1k5pQJhiGPxw4mB1zeUohZLk", "OKX 21"),
    ("GcFZHQVJ2icPGLrA9qPLq88b7eqBXSUcdL1utUtUfcSD", "OKX 22"),
    ("HnLezgQkNVWMp2AV6mcHM1Ljst32kfsoVnYUkvXuQpjg", "OKX 23"),
    ("44DwSkZbY2PVo9wfFP21D7HG7xf5rw8QaF6xSLGSfm7P", "OKX 30"),
    ("5URmUviWsAtcciFXqgM7f1jmhvBULdQDT47dqDkrJUi", "OKX 31"),
    ("5kiqH41rz2wPoNH5FuDJ3x8dB3EEe3XGoSWy2485tAp9", "OKX 32"),
    ("5VCwKtCXgCJ6kit5FybXjvriW3xELsFDhYrPSqtJNmcD", "OKX 33"),
    ("821dTn3JEhhqg11Q24ijxRBYXfKWngGMibTqHS8hWjZb", "Rollbit 1"),
    ("Cet3t77x2BBVSmiEFm8ZPoDSngbpso2RuWPL79Ky7SpA", "Swissborg 1"),
    ("Fe7SEekiKygziaEGKxsDsgLVzrCfNvVBvAYsaJBwFA8s", "Swissborg 2"),
    ("2XxP4kS2vfkiMvpLpGNxry3fPUYimsuAmSbqL1KnuwZ8", "Swissborg 3"),
    ("9qoUcyhKSWMbk6tqGUYQUpeosPcdUnJszG4eQKwfe4gL", "Swissborg 4"),
    ("2E1UKoiiZPwsp4vn6tUh5k61kG2UqYpT7oBrFaJUJXXd", "Swissborg 5"),
];

/// An exchange's name as it is written, from any casing of it: `htx` is
/// `HTX`. `None` for an exchange that is not in the table.
pub fn written(exchange: &str) -> Option<&'static str> {
    EXCHANGE_WALLETS.iter().filter_map(|(_, name)| name.split_whitespace().next()).find(|known| known.eq_ignore_ascii_case(exchange))
}
