#[derive(Clone, Copy, Debug)]
pub struct Source {
    pub name: &'static str,
    pub feed_url: &'static str,
}

pub const RSS_SOURCES: &[Source] = &[
    Source { name: "CNews", feed_url: "https://www.cnews.fr/rss.xml" },
    Source { name: "Numerama", feed_url: "https://www.numerama.com/feed/" },
    Source { name: "Frandroid", feed_url: "https://www.frandroid.com/feed" },
    Source { name: "Presse-citron", feed_url: "https://www.presse-citron.net/feed/" },
];

pub const FRONTIERES_GOOGLE_NEWS_RSS: &str =
    "https://news.google.com/rss/search";
