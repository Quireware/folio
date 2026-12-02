//! Chapter HTML sanitization built on an HTML5 allowlist parser (`ammonia`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use ammonia::Builder;

const STRIPPED_CONTENT_TAGS: [&str; 6] = ["form", "iframe", "object", "embed", "svg", "math"];

const ALLOWED_IMAGE_DATA_PREFIXES: [&str; 4] = [
    "data:image/jpeg;base64,",
    "data:image/png;base64,",
    "data:image/gif;base64,",
    "data:image/webp;base64,",
];

static CHAPTER_SANITIZER: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut builder = Builder::default();
    builder
        .add_clean_content_tags(STRIPPED_CONTENT_TAGS)
        .url_schemes(HashSet::new())
        .attribute_filter(|_tag, attr, value| {
            if is_url_attribute(attr) && is_protocol_relative(value) {
                return None;
            }
            Some(Cow::Borrowed(value))
        });
    builder
});

static KAVITA_SANITIZER: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut builder = Builder::default();
    builder
        .add_clean_content_tags(STRIPPED_CONTENT_TAGS)
        .url_schemes(HashSet::from(["http", "https", "data"]))
        .attribute_filter(|tag, attr, value| {
            if !is_url_attribute(attr) {
                return Some(Cow::Borrowed(value));
            }
            let trimmed = trim_url_control(value);
            if is_protocol_relative(trimmed) {
                return None;
            }
            if starts_with_ignore_ascii_case(trimmed, "data:") {
                if tag == "img" && attr == "src" && is_safe_raster_data_url(trimmed) {
                    return Some(Cow::Borrowed(value));
                }
                return None;
            }
            Some(Cow::Borrowed(value))
        });
    builder
});

/// Drop unsafe elements, attributes, and remote schemes from chapter HTML.
pub(crate) fn strip_chapter_html(input: &str) -> String {
    sanitize_chapter_html(input)
}

/// HTML that may be placed in the content frame.
///
/// Only safe structural/text tags and attributes survive; scripts, styles, forms,
/// active embeds (`iframe`, `svg`, `object`, `embed`, `math`), event handlers, and
/// remote or scriptable URLs are removed via an HTML5 allowlist parser.
pub fn sanitize_chapter_html(input: &str) -> String {
    CHAPTER_SANITIZER.clean(input).to_string()
}

/// Kavita page HTML. Active tags, event handlers, and scriptable URLs are removed.
/// `http`/`https` URLs and safe raster `data:image/*;base64,` image URLs are allowed.
pub fn sanitize_kavita_html(input: &str) -> String {
    KAVITA_SANITIZER.clean(input).to_string()
}

fn is_url_attribute(attr: &str) -> bool {
    matches!(attr, "src" | "href" | "cite")
}

fn trim_url_control(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_ascii_control() || ch.is_ascii_whitespace())
}

fn is_protocol_relative(value: &str) -> bool {
    let trimmed = trim_url_control(value);
    trimmed.starts_with("//") || trimmed.starts_with("\\\\") || trimmed.starts_with("/\\")
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn is_safe_raster_data_url(value: &str) -> bool {
    ALLOWED_IMAGE_DATA_PREFIXES
        .iter()
        .any(|prefix| starts_with_ignore_ascii_case(value, prefix))
}

#[cfg(test)]
mod tests {
    use super::{sanitize_chapter_html, sanitize_kavita_html};

    #[test]
    fn sanitizer_blocks_html5_parser_bypasses() {
        let payloads = [
            "<img/onerror=alert(1)>",
            "<img/src=\"x\"/onerror=alert(1)>",
            "<img src=\"x\"/onerror=alert(1)>",
            "<svg/onload=alert(1)>",
            "<scr<script></script>ipt>alert(1)</script>",
            "<iframe srcdoc=\"&lt;script&gt;alert(1)&lt;/script&gt;\"></iframe>",
            "<a href=\"&#x6a;avascript:alert(1)\">click</a>",
            "<a href=\"java&#x09;script:alert(1)\">click</a>",
            "<object data=\"javascript:alert(1)\"></object>",
            "<embed src=\"data:text/html,<script>alert(1)</script>\">",
            "<img src=\"data:image/svg+xml;base64,PHN2Zy8+\">",
            "<a href=\"data:text/html;base64,PHNjcmlwdD4=\">x</a>",
        ];
        for payload in payloads {
            for cleaned in [
                sanitize_chapter_html(payload),
                sanitize_kavita_html(payload),
            ] {
                let folded = cleaned.to_ascii_lowercase();
                assert!(!folded.contains("onerror"), "{payload} -> {cleaned}");
                assert!(!folded.contains("onload"), "{payload} -> {cleaned}");
                assert!(!folded.contains("<script"), "{payload} -> {cleaned}");
                assert!(!folded.contains("<iframe"), "{payload} -> {cleaned}");
                assert!(!folded.contains("<svg"), "{payload} -> {cleaned}");
                assert!(!folded.contains("<object"), "{payload} -> {cleaned}");
                assert!(!folded.contains("<embed"), "{payload} -> {cleaned}");
                assert!(!folded.contains("srcdoc"), "{payload} -> {cleaned}");
                assert!(!folded.contains("javascript:"), "{payload} -> {cleaned}");
                assert!(!folded.contains("data:"), "{payload} -> {cleaned}");
            }
        }
    }

    #[test]
    fn chapter_sanitizer_blocks_remote_and_protocol_relative_urls() {
        let raw = r#"<img src="hthttp://tp://evil.test/a.png"><img src="//evil.test/b.png"><img src="local.png">"#;
        let cleaned = sanitize_chapter_html(raw);
        let folded = cleaned.to_ascii_lowercase();
        assert!(!folded.contains("evil.test"), "{cleaned}");
        assert!(!folded.contains("http"), "{cleaned}");
        assert!(cleaned.contains("local.png"), "{cleaned}");
    }

    #[test]
    fn kavita_sanitizer_allows_http_and_safe_raster_data_images() {
        let raw = r#"<p>Hi</p><img src="https://kavita.test/a.jpg"><img src="data:image/png;base64,AAAA"><img src="//evil.test/b.png">"#;
        let cleaned = sanitize_kavita_html(raw);
        assert!(cleaned.contains("https://kavita.test/a.jpg"), "{cleaned}");
        assert!(cleaned.contains("data:image/png;base64,AAAA"), "{cleaned}");
        assert!(!cleaned.contains("evil.test"), "{cleaned}");
    }
}
