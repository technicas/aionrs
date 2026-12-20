//! PDF text extraction for the `Read` tool (REQ-047 phase 1).
//!
//! Text-only extraction via `pdf-extract` (pure Rust); page ranges are 1-based,
//! with explicit page count, file size, and character limits. Page rendering
//! and provider-native document blocks are out of scope for phase 1.

use std::path::Path;

/// Maximum accepted PDF file size (50 MB).
pub(crate) const MAX_PDF_SIZE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum pages read when `pages` is not specified.
pub(crate) const DEFAULT_PAGE_LIMIT: usize = 5;
/// Maximum pages selectable in one Read call.
pub(crate) const MAX_PAGES_PER_READ: usize = 50;
/// Maximum extracted characters returned in one Read call.
pub(crate) const MAX_PDF_TEXT_CHARS: usize = 100_000;

/// Whether `path` has a `.pdf` extension (case-insensitive).
pub(crate) fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

/// Parse a 1-based page selection string such as `"1-5"`, `"1,3,8"` or `"2-">
/// (no. invalid) against `total_pages`.
///
/// `None` selects the first `min(total_pages, DEFAULT_PAGE_LIMIT)` pages.
/// Returns ordered, de-duplicated 1-based page numbers.
pub(crate) fn parse_page_selection(pages: Option<&str>, total_pages: usize) -> Result<Vec<usize>, String> {
    if total_pages == 0 {
        return Err("PDF has no pages".to_owned());
    }
    let Some(raw) = pages else {
        return Ok((1..=total_pages.min(DEFAULT_PAGE_LIMIT)).collect());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("`pages` must not be empty; use e.g. \"1-3\" or \"1,4\"".to_owned());
    }

    let mut selected: Vec<usize> = Vec::new();
    for token in trimmed.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return Err(format!("Invalid pages selection '{raw}': empty segment"));
        }
        let (start, end) = if let Some((a, b)) = token.split_once('-') {
            let start = parse_page_number(a, raw)?;
            let end = parse_page_number(b, raw)?;
            if end < start {
                return Err(format!("Invalid page range '{token}': end page is before start page"));
            }
            (start, end)
        } else {
            let page = parse_page_number(token, raw)?;
            (page, page)
        };
        if end > total_pages {
            return Err(format!("Page {end} is out of range: the PDF has {total_pages} page(s)"));
        }
        for page in start..=end {
            if !selected.contains(&page) {
                selected.push(page);
            }
            if selected.len() > MAX_PAGES_PER_READ {
                return Err(format!(
                    "Pages selection exceeds the {MAX_PAGES_PER_READ}-page limit per Read call"
                ));
            }
        }
    }
    if selected.is_empty() {
        return Err(format!("Invalid pages selection '{raw}'"));
    }
    Ok(selected)
}

fn parse_page_number(raw: &str, whole: &str) -> Result<usize, String> {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value >= 1)
        .ok_or_else(|| format!("Invalid pages selection '{whole}': page numbers are 1-based integers"))
}

/// Render a compact page range description: `1-3` or `1, 4, 7-9`.
pub(crate) fn format_page_list(pages: &[usize]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut iter = pages.iter().copied().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while let Some(next) = iter.peek().copied() {
            if next == end + 1 {
                end = next;
                iter.next();
            } else {
                break;
            }
        }
        if end > start {
            parts.push(format!("{start}-{end}"));
        } else {
            parts.push(start.to_string());
        }
    }
    parts.join(", ")
}

/// Truncate text to at most `max_chars` characters, snapping to a char boundary.
fn truncate_chars(text: &str, max_chars: usize) -> (&str, bool) {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => (&text[..index], true),
        None => (text, false),
    }
}

/// Extract text from `file_path` according to the optional `pages` selection.
pub(crate) fn extract_pdf_text(file_path: &str, pages: Option<&str>) -> Result<String, String> {
    let path = Path::new(file_path);
    if !path.is_absolute() {
        return Err("file_path must be an absolute path".to_owned());
    }
    let metadata = std::fs::metadata(path).map_err(|error| format!("Failed to read PDF metadata: {error}"))?;
    if !metadata.is_file() {
        return Err("PDF path is not a regular file".to_owned());
    }
    if metadata.len() > MAX_PDF_SIZE_BYTES {
        return Err(format!(
            "PDF exceeds the {} byte size limit ({})",
            MAX_PDF_SIZE_BYTES,
            metadata.len()
        ));
    }
    if metadata.len() == 0 {
        return Err("PDF file is empty".to_owned());
    }

    let bytes = std::fs::read(path).map_err(|error| format!("Failed to read PDF: {error}"))?;
    if bytes.len() as u64 > MAX_PDF_SIZE_BYTES {
        return Err(format!(
            "PDF exceeds the {} byte size limit ({})",
            MAX_PDF_SIZE_BYTES,
            bytes.len()
        ));
    }
    let header_len = bytes.len().min(1024);
    if !bytes[..header_len].windows(5).any(|window| window == b"%PDF-") {
        return Err("File content is not a valid PDF document (missing %PDF- header)".to_owned());
    }

    // pdf-extract can panic on malformed structures (internal `expect`s);
    // convert any panic into a normal extraction error instead of crashing
    // the tool round.
    let extraction = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem_by_pages(&bytes)
    }));
    let page_texts = match extraction {
        Ok(Ok(pages)) => pages,
        Ok(Err(error)) => {
            return Err(format!(
                "Failed to extract PDF text: {error} (the PDF may be encrypted, corrupted, or unsupported)"
            ));
        }
        Err(_) => {
            return Err(
                "Failed to extract PDF text: the PDF structure is malformed or unsupported (parser aborted)".to_owned(),
            );
        }
    };
    let total_pages = page_texts.len();
    let selected = parse_page_selection(pages, total_pages)?;

    let mut out = String::new();
    out.push_str(&format!(
        "PDF: {file_path} ({total_pages} page(s) total; showing pages {})\n",
        format_page_list(&selected)
    ));
    for page in selected {
        out.push_str(&format!("\n=== Page {page} ===\n"));
        let text = page_texts.get(page - 1).map(String::as_str).unwrap_or("").trim_end();
        if text.trim().is_empty() {
            out.push_str("(page has no extractable text)\n");
        } else {
            out.push_str(text);
            out.push('\n');
        }
        if out.chars().count() > MAX_PDF_TEXT_CHARS {
            break;
        }
    }

    let (truncated, was_truncated) = truncate_chars(&out, MAX_PDF_TEXT_CHARS);
    if was_truncated {
        let mut result = truncated.to_owned();
        result.push_str(&format!(
            "\n... [PDF text truncated at {MAX_PDF_TEXT_CHARS} characters; request fewer pages]\n"
        ));
        return Ok(result);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "pdf_test.rs"]
mod pdf_test;
