//! Windows CF_HTML stores UTF-8 with byte offsets from the start of the block.

const START: &str = "<!--StartFragment-->";
const END: &str = "<!--EndFragment-->";

pub(super) fn extract(data: &[u8]) -> Option<&str> {
    let data = data.split(|&byte| byte == 0).next()?;
    let mut start = None;
    let mut end = None;
    for line in data.split(|&byte| byte == b'\n' || byte == b'\r').take(64) {
        if line.contains(&b'<') {
            break;
        }
        if let Some(value) = line.strip_prefix(b"StartFragment:") {
            start = std::str::from_utf8(value)
                .ok()?
                .trim()
                .parse::<usize>()
                .ok();
        }
        if let Some(value) = line.strip_prefix(b"EndFragment:") {
            end = std::str::from_utf8(value)
                .ok()?
                .trim()
                .parse::<usize>()
                .ok();
        }
        if start.is_some() && end.is_some() {
            break;
        }
    }
    if let (Some(start), Some(end)) = (start, end) {
        if let Some(fragment) = data
            .get(start..end)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
        {
            return Some(fragment);
        }
    }
    let document = std::str::from_utf8(data).ok()?;
    let (_, tail) = document.split_once("<!--StartFragment")?;
    let (_, tail) = tail.split_once("-->")?;
    let (fragment, _) = tail.split_once("<!--EndFragment")?;
    Some(fragment)
}

pub(super) fn encode(fragment: &str) -> String {
    let prefix = format!("<html><body>{START}");
    let suffix = format!("{END}</body></html>");
    let header = |a, b, c, d| {
        format!(
        "Version:1.0\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
    )
    };
    let start_html = header(0, 0, 0, 0).len();
    let start_fragment = start_html + prefix.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix.len();
    let header = header(start_html, end_html, start_fragment, end_fragment);
    format!("{header}{prefix}{fragment}{suffix}\0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_offsets_count_utf8_bytes() {
        let fragment = "<p>中文🙂</p>";
        assert_eq!(extract(encode(fragment).as_bytes()), Some(fragment));
        let legacy = "Version:0.9\rStartFragment:-1\rEndFragment:-1\r<body><!--StartFragment -->中文<!--EndFragment --></body>\0";
        assert_eq!(extract(legacy.as_bytes()), Some("中文"));
        assert_eq!(extract(b"StartFragment:999\nEndFragment:1\n"), None);
    }
}
