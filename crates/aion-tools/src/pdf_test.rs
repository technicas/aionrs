use std::fs;

use tempfile::tempdir;

use super::*;

/// Build a minimal valid PDF with one text line per page (Helvetica, uncompressed).
fn minimal_pdf(page_texts: &[&str]) -> Vec<u8> {
    let page_count = page_texts.len();
    let font_obj = 3 + page_count * 2; // catalog=1, pages=2, (page, content) pairs, then font
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    let kids: Vec<String> = (0..page_count).map(|i| format!("{} 0 R", 3 + i * 2)).collect();
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
        kids.join(" ")
    ));
    for (i, text) in page_texts.iter().enumerate() {
        let page_obj = 3 + i * 2;
        let content_obj = page_obj + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_obj} 0 R /Resources << /Font << /F1 {font_obj} 0 R >> >> >>"
        ));
        let stream = if text.is_empty() {
            String::new()
        } else {
            format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET\n")
        };
        objects.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", i + 1, body));
    }
    let xref_offset = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        objects.len() + 1
    ));
    pdf.into_bytes()
}

#[test]
fn parse_page_selection_defaults_to_first_five_pages() {
    assert_eq!(parse_page_selection(None, 3).unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_page_selection(None, 10).unwrap(), vec![1, 2, 3, 4, 5]);
    assert_eq!(parse_page_selection(None, 1).unwrap(), vec![1]);
}

#[test]
fn parse_page_selection_ranges_and_lists() {
    assert_eq!(parse_page_selection(Some("1-3"), 10).unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_page_selection(Some("2,4-5"), 10).unwrap(), vec![2, 4, 5]);
    assert_eq!(parse_page_selection(Some("1, 1, 2"), 10).unwrap(), vec![1, 2]);
    assert_eq!(parse_page_selection(Some("3"), 3).unwrap(), vec![3]);
}

#[test]
fn parse_page_selection_rejects_invalid_input() {
    assert!(parse_page_selection(None, 0).is_err());
    assert!(parse_page_selection(Some(""), 3).is_err());
    assert!(parse_page_selection(Some("   "), 3).is_err());
    assert!(parse_page_selection(Some("0"), 3).is_err());
    assert!(parse_page_selection(Some("1-0"), 3).is_err());
    assert!(parse_page_selection(Some("3-1"), 3).is_err());
    assert!(parse_page_selection(Some("1-4"), 3).is_err());
    assert!(parse_page_selection(Some("4"), 3).is_err());
    assert!(parse_page_selection(Some("1..2"), 3).is_err());
    assert!(parse_page_selection(Some("1,,2"), 3).is_err());
    assert!(parse_page_selection(Some("a"), 3).is_err());
    let too_many = parse_page_selection(Some("1-60"), 60);
    assert!(too_many.unwrap_err().contains("50-page limit"));
}

#[test]
fn format_page_list_compacts_ranges() {
    assert_eq!(format_page_list(&[1, 2, 3]), "1-3");
    assert_eq!(format_page_list(&[1, 3, 4, 5, 8]), "1, 3-5, 8");
    assert_eq!(format_page_list(&[2]), "2");
}

#[test]
fn extracts_text_from_valid_pdf_and_respects_pages() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sample.pdf");
    fs::write(&path, minimal_pdf(&["Hello page one", "Second page text"])).unwrap();

    let all = extract_pdf_text(path.to_str().unwrap(), None).unwrap();
    assert!(all.contains("2 page(s) total"), "{all}");
    assert!(all.contains("=== Page 1 ==="), "{all}");
    assert!(all.contains("Hello page one"), "{all}");
    assert!(all.contains("=== Page 2 ==="), "{all}");
    assert!(all.contains("Second page text"), "{all}");

    let only_second = extract_pdf_text(path.to_str().unwrap(), Some("2")).unwrap();
    assert!(only_second.contains("showing pages 2"), "{only_second}");
    assert!(only_second.contains("Second page text"), "{only_second}");
    assert!(!only_second.contains("Hello page one"), "{only_second}");

    let out_of_range = extract_pdf_text(path.to_str().unwrap(), Some("3")).unwrap_err();
    assert!(out_of_range.contains("out of range"), "{out_of_range}");
}

#[test]
fn reports_pages_without_extractable_text() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("empty-page.pdf");
    fs::write(&path, minimal_pdf(&["", "Has text"])).unwrap();

    let out = extract_pdf_text(path.to_str().unwrap(), Some("1-2")).unwrap();
    assert!(out.contains("(page has no extractable text)"), "{out}");
    assert!(out.contains("Has text"), "{out}");
}

#[test]
fn rejects_invalid_pdf_inputs() {
    let dir = tempdir().unwrap();

    let relative = extract_pdf_text("relative.pdf", None).unwrap_err();
    assert!(relative.contains("absolute path"), "{relative}");

    let missing_path = dir.path().join("missing.pdf");
    let missing = extract_pdf_text(missing_path.to_str().unwrap(), None).unwrap_err();
    assert!(missing.contains("Failed to read PDF metadata"), "{missing}");

    let not_pdf = dir.path().join("not.pdf");
    fs::write(&not_pdf, b"this is not a pdf").unwrap();
    let bad_header = extract_pdf_text(not_pdf.to_str().unwrap(), None).unwrap_err();
    assert!(bad_header.contains("missing %PDF- header"), "{bad_header}");

    let empty = dir.path().join("empty.pdf");
    fs::write(&empty, b"").unwrap();
    let empty_err = extract_pdf_text(empty.to_str().unwrap(), None).unwrap_err();
    assert!(empty_err.contains("empty"), "{empty_err}");

    let corrupt = dir.path().join("corrupt.pdf");
    fs::write(&corrupt, b"%PDF-1.4\nthis is garbage without objects").unwrap();
    let corrupt_err = extract_pdf_text(corrupt.to_str().unwrap(), None).unwrap_err();
    assert!(corrupt_err.contains("Failed to extract PDF text"), "{corrupt_err}");

    let dir_path = dir.path().join("folder.pdf");
    fs::create_dir_all(&dir_path).unwrap();
    let not_file = extract_pdf_text(dir_path.to_str().unwrap(), None).unwrap_err();
    assert!(not_file.contains("not a regular file"), "{not_file}");
}

#[test]
fn is_pdf_path_matches_case_insensitive_extension() {
    assert!(is_pdf_path(std::path::Path::new("/x/a.pdf")));
    assert!(is_pdf_path(std::path::Path::new("/x/a.PDF")));
    assert!(!is_pdf_path(std::path::Path::new("/x/a.txt")));
    assert!(!is_pdf_path(std::path::Path::new("/x/pdf")));
}
