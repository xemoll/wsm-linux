//! DAV XML generation and minimal parsing helpers.

use std::time::SystemTime;

use crate::locks::LOCK_TIMEOUT_SECS;
use crate::Lock;

pub(crate) struct PropEntry<'a> {
    pub href: String,
    pub display_name: &'a str,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
    pub len: Option<u64>,
    pub etag: Option<String>,
    pub content_type: Option<&'a str>,
}

pub(crate) fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' => {}
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn propfind_xml(entries: &[PropEntry<'_>]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">",
    );
    for entry in entries {
        out.push_str("<D:response><D:href>");
        out.push_str(&escape_xml(&entry.href));
        out.push_str("</D:href><D:propstat><D:prop><D:displayname>");
        out.push_str(&escape_xml(entry.display_name));
        out.push_str("</D:displayname><D:resourcetype>");
        if entry.is_dir {
            out.push_str("<D:collection/>");
        }
        out.push_str("</D:resourcetype>");
        if let Some(modified) = entry.modified {
            out.push_str("<D:getlastmodified>");
            out.push_str(&escape_xml(&httpdate::fmt_http_date(modified)));
            out.push_str("</D:getlastmodified>");
        }
        if !entry.is_dir {
            if let Some(len) = entry.len {
                out.push_str(&format!("<D:getcontentlength>{len}</D:getcontentlength>"));
            }
            if let Some(etag) = &entry.etag {
                out.push_str("<D:getetag>");
                out.push_str(&escape_xml(etag));
                out.push_str("</D:getetag>");
            }
            if let Some(content_type) = entry.content_type {
                out.push_str("<D:getcontenttype>");
                out.push_str(&escape_xml(content_type));
                out.push_str("</D:getcontenttype>");
            }
        }
        out.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
    }
    out.push_str("</D:multistatus>");
    out
}

pub(crate) fn lockdiscovery_xml(lock: &Lock) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>",
    );
    out.push_str("<D:locktype><D:write/></D:locktype>");
    out.push_str("<D:lockscope><D:exclusive/></D:lockscope>");
    out.push_str("<D:depth>infinity</D:depth>");
    if let Some(owner) = &lock.owner {
        out.push_str("<D:owner>");
        out.push_str(&escape_xml(owner));
        out.push_str("</D:owner>");
    }
    out.push_str(&format!(
        "<D:timeout>Second-{LOCK_TIMEOUT_SECS}</D:timeout>"
    ));
    out.push_str("<D:locktoken><D:href>");
    out.push_str(&escape_xml(&lock.token));
    out.push_str("</D:href></D:locktoken>");
    out.push_str("<D:lockroot><D:href>");
    out.push_str(&escape_xml(&lock.href));
    out.push_str("</D:href></D:lockroot>");
    out.push_str("</D:activelock></D:lockdiscovery></D:prop>");
    out
}

/// Best-effort extraction of the text inside a `<owner>` element.
pub(crate) fn extract_owner(xml: &str) -> Option<String> {
    let (qname, text_start) = find_owner_open(xml)?;
    let rest = &xml[text_start..];
    let close = format!("</{qname}");
    let end = find_close(rest, &close)?;
    let inner = &rest[..end];
    let text = strip_tags(inner);
    let text = unescape_basic(text.trim());
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn find_owner_open(xml: &str) -> Option<(String, usize)> {
    let bytes = xml.as_bytes();
    let mut cursor = 0;
    while let Some(rel) = xml[cursor..].find('<') {
        let start = cursor + rel;
        let mut j = start + 1;
        if j >= bytes.len() {
            break;
        }
        while j < bytes.len() && matches!(bytes[j], b'/' | b'?' | b'!') {
            j += 1;
        }
        let name_start = j;
        while j < bytes.len()
            && bytes[j] != b'>'
            && bytes[j] != b'/'
            && !bytes[j].is_ascii_whitespace()
        {
            j += 1;
        }
        let qname = &xml[name_start..j];
        let Some(gt_rel) = xml[j..].find('>') else {
            break;
        };
        let gt = j + gt_rel;
        let local = qname.rsplit(':').next().unwrap_or(qname);
        let self_closing = gt > 0 && bytes[gt - 1] == b'/';
        if local == "owner" && !qname.is_empty() && !self_closing {
            return Some((qname.to_owned(), gt + 1));
        }
        cursor = gt + 1;
    }
    None
}

fn find_close(xml: &str, close_prefix: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = xml[from..].find(close_prefix) {
        let idx = from + rel;
        let after = idx + close_prefix.len();
        match xml[after..].chars().next() {
            Some(ch) if ch == '>' || ch.is_whitespace() => return Some(idx),
            _ => from = after,
        }
    }
    None
}

fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn unescape_basic(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
