pub struct Source {
    pub name: &'static str,
    pub feed_url: &'static str,
}

// Frontières is intentionally configured as a source but its editorial RSS URL
// is not publicly verified. The endpoint below is a placeholder for feed discovery
// and is expected to report unavailable until an official feed is confirmed.
pub const SOURCES: &[&Source] = &[
    &Source { name: "CNews", feed_url: "https://www.cnews.fr/rss.xml" },
    &Source { name: "Numerama", feed_url: "https://www.numerama.com/feed/" },
    &Source { name: "Frontières", feed_url: "https://frontieresmedia.fr/feed/" },
    &Source { name: "Frandroid", feed_url: "https://www.frandroid.com/feed" },
    &Source { name: "Presse-citron", feed_url: "https://www.presse-citron.net/feed/" },
];
