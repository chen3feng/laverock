//! Text extraction for PDF import.
//!
//! Only text-based PDFs are supported: a scanned page has no text layer and
//! the extraction comes back empty. `pdftotext` (poppler) is preferred when
//! it is installed. Its TSV mode reports each word's position and font size,
//! which lets us keep superscripts ("10^-43"), drop footnote reference marks,
//! and remove footnote paragraphs set in a smaller font. Without poppler, the
//! pure-Rust `pdf-extract` crate is used, so the feature still works on
//! machines that have no extra tools (with lower fidelity).
//!
//! The cleaned text is fed to [`crate::booktext::parse`], which detects
//! chapter headings and splits paragraphs into speech segments.

use laverock_core::hide_console;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

/// Largest PDF accepted by the import endpoint. A typical book is a few MB;
/// this leaves room for image-heavy (but still text) layouts.
pub const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;

/// Why a PDF could not be turned into text. The route maps these to
/// localized messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractError {
    /// The file has no text layer (a scan) or is encrypted.
    NoText,
    /// The file is not a readable PDF.
    Unreadable,
}

/// Extract text from a text-based PDF and clean it for the book parser.
/// `skip_front_matter` drops the title/copyright pages and the printed table
/// of contents, which would otherwise become tiny junk chapters.
pub fn extract(bytes: &[u8], skip_front_matter: bool) -> Result<String, ExtractError> {
    // TSV keeps each word's position and font size. It is the best source:
    // superscripts stay distinguishable and footnotes can be recognized by
    // their smaller font.
    if let Some(pages) = extract_tsv(bytes) {
        return Ok(clean_pages(pages, skip_front_matter));
    }
    // A poppler too old for `-tsv` (or a malformed TSV stream) still gets the
    // layout text, which keeps page breaks and indentation.
    if let Some(raw) = extract_layout(bytes) {
        return Ok(clean(&raw, skip_front_matter, true));
    }
    let raw = pdf_extract::extract_text_from_mem(bytes).map_err(|_| ExtractError::Unreadable)?;
    if raw.trim().is_empty() {
        return Err(ExtractError::NoText);
    }
    Ok(clean(&raw, skip_front_matter, false))
}

/// Run `pdftotext` with one output mode and return its standard output.
fn run_pdftotext(bytes: &[u8], mode: &str) -> Option<String> {
    let program = pdftotext_path()?;
    let path = temp_pdf_path();
    std::fs::write(&path, bytes).ok()?;
    let mut cmd = Command::new(&program);
    cmd.arg(mode)
        .arg("-enc")
        .arg("UTF-8")
        .arg("-q")
        .arg(&path)
        .arg("-");
    hide_console(&mut cmd);
    let output = cmd.output();
    let _ = std::fs::remove_file(&path);
    let output = output.ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn extract_layout(bytes: &[u8]) -> Option<String> {
    let raw = run_pdftotext(bytes, "-layout")?;
    (!raw.trim().is_empty()).then_some(raw)
}

fn extract_tsv(bytes: &[u8]) -> Option<Vec<Vec<String>>> {
    let raw = run_pdftotext(bytes, "-tsv")?;
    let pages = parse_tsv(&raw);
    if pages.is_empty() {
        return None;
    }
    let pages = reconstruct_pages(pages);
    (!pages.is_empty()).then_some(pages)
}

/// The app is often launched from Finder, whose `PATH` is minimal, so the
/// usual Homebrew/MacPorts locations are checked before `PATH`.
fn pdftotext_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LAVEROCK_PDFTOTEXT") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["pdftotext.exe"]
    } else {
        &["pdftotext"]
    };
    let dirs = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/usr/bin",
    ];
    for dir in dirs {
        for name in names {
            let path = Path::new(dir).join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn temp_pdf_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "laverock-import-{}-{nanos}.pdf",
        std::process::id()
    ))
}

/// A word from `pdftotext -tsv`. `top` grows downward, so a superscript sits
/// slightly above the line and a subscript slightly below it.
struct Word {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    text: String,
}

struct Line {
    words: Vec<Word>,
}

impl Line {
    fn left(&self) -> f64 {
        self.words.first().map(|word| word.left).unwrap_or(0.0)
    }

    fn right(&self) -> f64 {
        self.words
            .iter()
            .map(|word| word.left + word.width)
            .fold(f64::MIN, f64::max)
    }

    fn top(&self) -> f64 {
        self.words
            .iter()
            .map(|word| word.top)
            .fold(f64::MAX, f64::min)
    }

    fn height(&self) -> f64 {
        median(
            &self
                .words
                .iter()
                .map(|word| word.height)
                .collect::<Vec<_>>(),
        )
    }
}

struct Paragraph {
    top: f64,
    lines: Vec<Line>,
}

struct Page {
    height: f64,
    paragraphs: Vec<Paragraph>,
}

/// Parse the TSV stream into pages and paragraphs. Words arrive in reading
/// order; a change of `(par_num, block_num)` starts a paragraph and a change
/// of `line_num` starts a line.
fn parse_tsv(raw: &str) -> Vec<Page> {
    let mut pages: Vec<Page> = Vec::new();
    let mut current_page = usize::MAX;
    let mut current_paragraph = (u32::MAX, u32::MAX);
    let mut current_line = u32::MAX;
    for raw_line in raw.lines() {
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() < 12 {
            continue;
        }
        match fields[0] {
            "1" => {
                let Ok(page_number) = fields[1].parse::<usize>() else {
                    continue;
                };
                if page_number == 0 {
                    continue;
                }
                while pages.len() < page_number {
                    pages.push(Page {
                        height: 842.0,
                        paragraphs: Vec::new(),
                    });
                }
                pages[page_number - 1].height = fields[9].parse::<f64>().unwrap_or(842.0);
                current_page = page_number - 1;
                current_paragraph = (u32::MAX, u32::MAX);
                current_line = u32::MAX;
            }
            "5" => {
                let (Ok(page_number), Ok(par), Ok(block), Ok(line)) = (
                    fields[1].parse::<usize>(),
                    fields[2].parse::<u32>(),
                    fields[3].parse::<u32>(),
                    fields[4].parse::<u32>(),
                ) else {
                    continue;
                };
                if page_number == 0 {
                    continue;
                }
                while pages.len() < page_number {
                    pages.push(Page {
                        height: 842.0,
                        paragraphs: Vec::new(),
                    });
                }
                let page = &mut pages[page_number - 1];
                let key = (par, block);
                if current_page != page_number - 1 || current_paragraph != key {
                    page.paragraphs.push(Paragraph {
                        top: f64::MAX,
                        lines: Vec::new(),
                    });
                    current_page = page_number - 1;
                    current_paragraph = key;
                    current_line = u32::MAX;
                }
                let top = fields[7].parse::<f64>().unwrap_or(0.0);
                let Some(paragraph) = page.paragraphs.last_mut() else {
                    continue;
                };
                paragraph.top = paragraph.top.min(top);
                if current_line != line {
                    paragraph.lines.push(Line { words: Vec::new() });
                    current_line = line;
                }
                let Some(line) = paragraph.lines.last_mut() else {
                    continue;
                };
                line.words.push(Word {
                    left: fields[6].parse::<f64>().unwrap_or(0.0),
                    top,
                    width: fields[8].parse::<f64>().unwrap_or(0.0),
                    height: fields[9].parse::<f64>().unwrap_or(0.0),
                    text: fields[11..].join("\t"),
                });
            }
            _ => {}
        }
    }
    pages
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Left,
    Right,
    Full,
}

/// Turn TSV pages into cleaned page lines. Paragraphs in a smaller font at
/// the bottom of a page are footnotes and are dropped; superscripts are
/// marked with `^`, footnote reference marks disappear. Lines are reordered
/// by column so a two-column paper is read down one column and then the
/// next instead of alternating between them.
fn reconstruct_pages(pages: Vec<Page>) -> Vec<Vec<String>> {
    let body_height = body_height(&pages);
    // A running header or footer repeated across pages must be dropped before
    // column ordering. Otherwise it is swept into the column next to it and
    // lands in the middle of the page, where the page-edge cleaners no longer
    // see it.
    let mut margin_counts: HashMap<String, usize> = HashMap::new();
    for page in &pages {
        let mut seen = HashSet::new();
        for paragraph in &page.paragraphs {
            if is_footnote_paragraph(paragraph, page.height, body_height) {
                continue;
            }
            for line in &paragraph.lines {
                if line.words.is_empty() || !in_margin(line, page.height) {
                    continue;
                }
                let text = normalize_line(&line_text(&line.words));
                if !text.is_empty() && seen.insert(text.clone()) {
                    *margin_counts.entry(text).or_insert(0) += 1;
                }
            }
        }
    }
    let page_count = pages.len();
    // Headers and footers often alternate between odd and even pages, so the
    // same text may appear on only half the pages. A quarter of the pages is
    // enough to mark it as running text, not content.
    let is_repeated = |text: &str| {
        let text = normalize_line(text);
        margin_counts
            .get(&text)
            .is_some_and(|count| *count >= 3 && count * 4 >= page_count)
    };

    let mut out = Vec::new();
    for page in pages {
        let mut groups: Vec<Vec<&Line>> = Vec::new();
        for paragraph in &page.paragraphs {
            if is_footnote_paragraph(paragraph, page.height, body_height) {
                continue;
            }
            let kept: Vec<&Line> = paragraph
                .lines
                .iter()
                .filter(|line| {
                    if line.words.is_empty() {
                        return false;
                    }
                    if !in_margin(line, page.height) {
                        return true;
                    }
                    let text = normalize_line(&line_text(&line.words));
                    !is_page_number(&text) && !is_repeated(&text)
                })
                .collect();
            if !kept.is_empty() {
                groups.push(kept);
            }
        }
        let lines: Vec<&Line> = groups.iter().flatten().copied().collect();
        if lines.is_empty() {
            continue;
        }
        // A contents page is a table of aligned rows; reordering its columns
        // would split "27  Ice Time" into unrelated blocks. Keep row order so
        // the page still reads as a table of contents and gets dropped.
        let is_toc_page = lines
            .iter()
            .any(|line| is_toc_marker(&line_text(&line.words)));
        let gutter = if is_toc_page {
            None
        } else {
            find_gutter(&lines)
        };
        // A single-column page keeps the extractor's paragraph grouping and
        // splits at indented first lines; only a real two-column page is
        // reordered.
        let paragraphs = match gutter {
            Some(gutter) => {
                merge_split_headings(group_paragraphs(&order_lines(lines, Some(gutter))))
            }
            None => merge_split_headings(single_column_paragraphs(&groups)),
        };
        let mut page_lines: Vec<String> = Vec::new();
        for (index, paragraph) in paragraphs.into_iter().enumerate() {
            if index > 0 {
                page_lines.push(String::new());
            }
            page_lines.extend(paragraph.split('\n').map(str::to_string));
        }
        if page_lines.iter().any(|line| !line.trim().is_empty()) {
            out.push(page_lines);
        }
    }
    out
}

/// Paragraphs on a single-column page. `pdftotext` sometimes reports a whole
/// page as one block even though the printed page has several paragraphs, so
/// an indented first line starts a new one.
fn single_column_paragraphs(groups: &[Vec<&Line>]) -> Vec<String> {
    let mut paragraphs = Vec::new();
    for lines in groups {
        let body_left = lines
            .iter()
            .map(|line| line.left())
            .fold(f64::MAX, f64::min);
        let mut current: Vec<String> = Vec::new();
        for line in lines {
            let text = line_text(&line.words);
            if text.is_empty() {
                continue;
            }
            let indented = line.left() > body_left + 6.0;
            if starts_with_closing_punctuation(&text) && !current.is_empty() {
                if let Some(last) = current.last_mut() {
                    last.push_str(&text);
                }
            } else if indented && !current.is_empty() {
                paragraphs.push(current.join("\n"));
                current.clear();
                current.push(text);
            } else {
                current.push(text);
            }
        }
        if !current.is_empty() {
            paragraphs.push(current.join("\n"));
        }
    }
    paragraphs
}

fn is_footnote_paragraph(paragraph: &Paragraph, page_height: f64, body_height: f64) -> bool {
    let heights: Vec<f64> = paragraph
        .lines
        .iter()
        .flat_map(|line| line.words.iter().map(|word| word.height))
        .collect();
    !heights.is_empty()
        && median(&heights) < body_height * 0.85
        && paragraph.top > page_height * 0.6
}

/// The top and bottom strips of a page where running headers, footers and
/// page numbers live. The thresholds are deliberately tight: body text often
/// reaches close to the bottom margin.
fn in_margin(line: &Line, page_height: f64) -> bool {
    let top = line.top();
    top < page_height * 0.06 || top > page_height * 0.95
}

/// Find the x position where the left column ends and the right column
/// begins. A gutter is a range of x positions covered by much less text than
/// the page's densest column: full-width titles, abstracts and tables cross
/// it, but only for a small part of the page. Comparing against the densest
/// column rather than the page height keeps this working for sparse pages too.
fn find_gutter(lines: &[&Line]) -> Option<f64> {
    let min_left = lines
        .iter()
        .map(|line| line.left())
        .fold(f64::MAX, f64::min);
    let max_right = lines
        .iter()
        .map(|line| line.right())
        .fold(f64::MIN, f64::max);
    if max_right - min_left < 240.0 {
        return None;
    }
    let start = min_left + 20.0;
    let end = max_right - 20.0;
    if end <= start {
        return None;
    }
    let mut samples: Vec<(f64, f64)> = Vec::new();
    let mut max_coverage: f64 = 0.0;
    let mut x = start;
    while x <= end {
        let coverage = vertical_coverage(lines, x);
        max_coverage = max_coverage.max(coverage);
        samples.push((x, coverage));
        x += 1.0;
    }
    let threshold = max_coverage * 0.55;

    // A low run is a gutter candidate. Prefer the run covered by the least
    // text: a figure's internal whitespace may be wider than the real gutter
    // but is crossed by more of the surrounding text.
    let mut best: Option<(f64, f64, f64)> = None;
    let mut run_start: Option<f64> = None;
    let consider = |run: f64, x: f64, best: &mut Option<(f64, f64, f64)>| {
        if x - run < 6.0 {
            return;
        }
        let left = lines.iter().filter(|line| line.right() <= x).count();
        let right = lines.iter().filter(|line| line.left() >= run).count();
        if left < 3 || right < 3 {
            return;
        }
        let coverage = vertical_coverage(lines, (run + x) / 2.0);
        let replace = match *best {
            None => true,
            Some((best_start, best_end, best_coverage)) => {
                coverage < best_coverage
                    || (coverage == best_coverage && x - run > best_end - best_start)
            }
        };
        if replace {
            *best = Some((run, x, coverage));
        }
    };
    for (x, coverage) in samples {
        if coverage < threshold {
            run_start.get_or_insert(x);
        } else if let Some(run) = run_start.take() {
            consider(run, x, &mut best);
        }
    }
    if let Some(run) = run_start {
        consider(run, end, &mut best);
    }
    let (run_start, _, _) = best?;
    // Return the left column's right edge, not the start of the low run: the
    // run can begin a little before it because of sampling.
    Some(
        lines
            .iter()
            .filter(|line| line.right() <= run_start)
            .map(|line| line.right())
            .fold(f64::MIN, f64::max),
    )
}

/// Length of the page covered by lines that cross `x`.
fn vertical_coverage(lines: &[&Line], x: f64) -> f64 {
    let mut intervals: Vec<(f64, f64)> = lines
        .iter()
        .filter(|line| line.left() <= x && x <= line.right())
        .map(|line| (line.top(), line.top() + line.height()))
        .collect();
    intervals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut covered = 0.0;
    let mut current: Option<(f64, f64)> = None;
    for (start, end) in intervals {
        match current {
            None => current = Some((start, end)),
            Some((current_start, current_end)) if start <= current_end => {
                current = Some((current_start, current_end.max(end)));
            }
            Some((current_start, current_end)) => {
                covered += current_end - current_start;
                current = Some((start, end));
            }
        }
    }
    if let Some((start, end)) = current {
        covered += end - start;
    }
    covered
}

/// Sort lines into reading order: full-width lines separate horizontal bands;
/// inside a band the left column is read before the right column.
fn order_lines(lines: Vec<&Line>, gutter: Option<f64>) -> Vec<(Column, &Line)> {
    let mut sorted = lines;
    sorted.sort_by(|a, b| {
        a.top()
            .partial_cmp(&b.top())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                a.left()
                    .partial_cmp(&b.left())
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    let Some(gutter) = gutter else {
        // A single-column page: treat every line as the left column so an
        // indented first line still starts a paragraph.
        return sorted
            .into_iter()
            .map(|line| (Column::Left, line))
            .collect();
    };
    let mut out = Vec::new();
    let mut band = Vec::new();
    for line in sorted {
        let column = if line.left() < gutter && line.right() > gutter {
            Column::Full
        } else if line.right() <= gutter {
            Column::Left
        } else {
            Column::Right
        };
        if column == Column::Full {
            flush_band(&mut band, &mut out);
            out.push((Column::Full, line));
        } else {
            band.push((column, line));
        }
    }
    flush_band(&mut band, &mut out);
    out
}

fn flush_band<'a>(band: &mut Vec<(Column, &'a Line)>, out: &mut Vec<(Column, &'a Line)>) {
    if band.is_empty() {
        return;
    }
    let mut left = Vec::new();
    let mut right = Vec::new();
    for (column, line) in band.drain(..) {
        if column == Column::Right {
            right.push(line);
        } else {
            left.push(line);
        }
    }
    sort_by_position(&mut left);
    sort_by_position(&mut right);
    out.extend(left.into_iter().map(|line| (Column::Left, line)));
    out.extend(right.into_iter().map(|line| (Column::Right, line)));
}

fn sort_by_position(lines: &mut [&Line]) {
    lines.sort_by(|a, b| {
        a.top()
            .partial_cmp(&b.top())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                a.left()
                    .partial_cmp(&b.left())
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
}

/// Group ordered lines into paragraphs. A new paragraph starts at a column
/// change, a wider-than-normal vertical gap, or an indented first line.
fn group_paragraphs(ordered: &[(Column, &Line)]) -> Vec<String> {
    let mut lefts = [f64::MAX; 2];
    for (column, line) in ordered {
        match column {
            Column::Left => lefts[0] = lefts[0].min(line.left()),
            Column::Right => lefts[1] = lefts[1].min(line.left()),
            Column::Full => {}
        }
    }
    let mut gaps = Vec::new();
    let mut previous: Option<(Column, &Line)> = None;
    for (column, line) in ordered {
        if let Some((previous_column, previous_line)) = previous {
            if previous_column == *column {
                let gap = line.top() - previous_line.top();
                if gap > 0.0 && gap < 60.0 {
                    gaps.push(gap);
                }
            }
        }
        previous = Some((*column, line));
    }
    let normal_gap = if gaps.is_empty() { 0.0 } else { median(&gaps) };
    let gap_limit = normal_gap * 1.45;

    let mut paragraphs = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut previous: Option<(Column, &Line)> = None;
    for (column, line) in ordered {
        let text = line_text(&line.words);
        if text.is_empty() {
            continue;
        }
        let mut new_paragraph = current.is_empty();
        if let Some((previous_column, previous_line)) = previous {
            if previous_column != *column {
                new_paragraph = true;
            } else {
                let gap = line.top() - previous_line.top();
                if gap_limit > 0.0 && gap > gap_limit {
                    new_paragraph = true;
                }
                if !matches!(column, Column::Full) {
                    let base = match column {
                        Column::Left => lefts[0],
                        Column::Right => lefts[1],
                        Column::Full => line.left(),
                    };
                    if line.left() > base + 6.0 {
                        new_paragraph = true;
                    }
                }
                if (line.height() - previous_line.height()).abs() > 2.0 {
                    new_paragraph = true;
                }
            }
        }
        if new_paragraph && !current.is_empty() {
            paragraphs.push(current.join("\n"));
            current.clear();
        }
        if starts_with_closing_punctuation(&text) && !current.is_empty() {
            if let Some(last) = current.last_mut() {
                last.push_str(&text);
            }
        } else {
            current.push(text);
        }
        previous = Some((*column, line));
    }
    if !current.is_empty() {
        paragraphs.push(current.join("\n"));
    }
    paragraphs
}

/// Some PDFs put a chapter number and its title in separate columns, so TSV
/// reports "28" and "THE MYSTERIOUS BIPED" as separate paragraphs. Join them
/// when the number is alone and the next paragraph is an uppercase title.
fn merge_split_headings(paragraphs: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = paragraphs.into_iter().peekable();
    while let Some(paragraph) = iter.next() {
        if is_chapter_number(&paragraph) {
            if let Some(next) = iter.peek() {
                let merged = format!("{} {}", paragraph.trim(), next.trim());
                if is_uppercase_title(next)
                    || (next.chars().count() <= 80
                        && crate::booktext::chapter_heading(&merged).is_some())
                {
                    let next = iter.next().expect("peeked paragraph");
                    out.push(format!("{} {}", paragraph.trim(), next.trim()));
                    continue;
                }
                // The next line is already a heading on its own ("1" then
                // "Introduction"). Keep it recognizable and drop the section
                // number instead of producing a line that is no heading.
                if next.chars().count() <= 80 && crate::booktext::chapter_heading(next).is_some() {
                    out.push(iter.next().expect("peeked paragraph"));
                    continue;
                }
            }
        }
        out.push(paragraph);
    }
    out
}

fn is_chapter_number(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && text.len() <= 3 && text.chars().all(|c| c.is_ascii_digit())
}

fn is_uppercase_title(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.contains('\n') || text.chars().count() > 80 {
        return false;
    }
    if text
        .chars()
        .any(|c| matches!(c, '。' | '，' | '；' | ';' | '.'))
    {
        return false;
    }
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 3 {
        return false;
    }
    if !text.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| !c.is_alphabetic());
        word.chars().filter(|c| c.is_alphabetic()).count() >= 3
            && word
                .chars()
                .all(|c| c.is_alphabetic() || matches!(c, '-' | '’' | '\''))
    }) {
        return false;
    }
    let uppercase = letters.iter().filter(|c| c.is_uppercase()).count();
    uppercase * 10 >= letters.len() * 7
}

/// The body font is the most common word height in the book.
fn body_height(pages: &[Page]) -> f64 {
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for page in pages {
        for paragraph in &page.paragraphs {
            for line in &paragraph.lines {
                for word in &line.words {
                    *counts
                        .entry((word.height * 10.0).round() as i64)
                        .or_default() += 1;
                }
            }
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .map(|(key, _)| key as f64 / 10.0)
        .unwrap_or(0.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Normal,
    Superscript,
    Subscript,
}

/// Join one line's words, restoring superscripts and dropping footnote
/// reference marks. A superscript number after "10" or a unit is an
/// exponent ("10^-43", "km^3"); after anything else it is a footnote
/// reference and is removed. Superscript letters are ordinal suffixes
/// ("4th") or abbreviations ("Dr").
fn line_text(words: &[Word]) -> String {
    if words.is_empty() {
        return String::new();
    }
    let heights: Vec<f64> = words.iter().map(|word| word.height).collect();
    let tops: Vec<f64> = words.iter().map(|word| word.top).collect();
    let line_height = median(&heights);
    let line_top = median(&tops);
    let mut out = String::new();
    let mut last = Last::Normal;
    let mut previous = String::new();
    for word in words {
        let small = word.height < line_height * 0.8;
        let superscript = small && word.top < line_top - 1.0;
        let subscript = small && word.top > line_top + 1.0;
        if superscript {
            if matches!(word.text.as_str(), "*" | "†" | "‡" | "§") {
                continue;
            }
            if is_numeric(&word.text) {
                if is_exponent_base(&previous) {
                    out.push('^');
                    out.push_str(&word.text);
                    last = Last::Superscript;
                }
                // Otherwise it is a footnote reference: drop it.
            } else {
                out.push_str(&word.text);
                last = Last::Superscript;
            }
            previous = word.text.clone();
        } else if subscript {
            out.push_str(&word.text);
            previous = word.text.clone();
            last = Last::Subscript;
        } else {
            let attach = out.is_empty()
                || is_closing_punctuation(&word.text)
                || (matches!(last, Last::Superscript | Last::Subscript)
                    && word.text.chars().count() == 1
                    && word.text.chars().all(|c| c.is_uppercase()))
                || (out.chars().last().is_some_and(crate::booktext::is_cjk)
                    && word
                        .text
                        .chars()
                        .next()
                        .is_some_and(crate::booktext::is_cjk));
            if !attach {
                out.push(' ');
            }
            out.push_str(&word.text);
            previous = word.text.clone();
            last = Last::Normal;
        }
    }
    out
}

/// "10", "mc", "(10", "=mc", and common units take a superscript exponent.
fn is_exponent_base(text: &str) -> bool {
    let base = text.trim_start_matches(['(', '=']);
    matches!(
        base,
        "10" | "mc"
            | "c"
            | "e"
            | "m"
            | "s"
            | "km"
            | "cm"
            | "mm"
            | "kg"
            | "g"
            | "mg"
            | "K"
            | "x"
            | "H"
            | "O"
            | "N"
            | "C"
            | "S"
            | "P"
            | "R"
    ) || base.ends_with("10")
        || base.ends_with("mc")
}

fn is_numeric(text: &str) -> bool {
    let text = text.replace(',', "");
    let text = text.trim_start_matches(['-', '−']);
    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
}

/// Closing punctuation attaches to the word before it instead of getting a
/// space of its own.
fn is_closing_punctuation(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_closing_char)
}

fn starts_with_closing_punctuation(text: &str) -> bool {
    text.chars().next().is_some_and(is_closing_char)
}

fn is_closing_char(c: char) -> bool {
    matches!(
        c,
        ',' | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
            | '”'
            | '’'
            | '…'
            | '，'
            | '。'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '）'
            | '》'
            | '」'
            | '』'
            | '】'
    )
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted[sorted.len() / 2]
}

/// Drop running headers/footers and page numbers, optionally the front
/// matter, then rejoin hyphenated line breaks.
fn clean_pages(mut pages: Vec<Vec<String>>, skip_front_matter: bool) -> String {
    if pages.len() > 1 {
        strip_running_headers(&mut pages);
        strip_page_numbers(&mut pages);
    }
    if skip_front_matter {
        pages = drop_front_matter(pages);
    }
    dehyphenate(&join_pages(&pages))
}

/// Normalize pages, drop running headers/footers and page numbers, and (when
/// asked) the front matter, then rejoin hyphenated line breaks. Used by the
/// `-layout` and pure-Rust fallbacks.
fn clean(raw: &str, skip_front_matter: bool, layout: bool) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut pages = split_pages(&normalized);
    if layout {
        for page in pages.iter_mut() {
            strip_footnotes(page);
        }
    }
    if pages.len() > 1 {
        strip_running_headers(&mut pages);
        strip_page_numbers(&mut pages);
    }
    if skip_front_matter {
        pages = drop_front_matter(pages);
    }
    dehyphenate(&join_pages(&pages))
}

/// Join cleaned pages into one text and repair paragraph breaks that a page
/// edge or a layout gap left in the middle of a sentence. A book's text flows
/// across pages, so a page break is a paragraph break only when the previous
/// page ended a sentence; otherwise the two halves must stay in one block or
/// the narration stops mid-sentence.
fn join_pages(pages: &[Vec<String>]) -> String {
    let joined = pages
        .iter()
        .map(|page| page.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n");
    repair_mid_sentence_breaks(&joined)
}

/// Drop a blank line when the line before it does not end a sentence and is
/// prose: the next block continues that sentence rather than starting a new
/// paragraph. Headings (all caps, bare numbers) are left alone, and a line
/// that ends a sentence keeps its paragraph break.
fn repair_mid_sentence_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = false;
    let mut previous: Option<&str> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            blank = true;
            continue;
        }
        if let Some(prev) = previous {
            out.push('\n');
            if blank && !continues_sentence(prev, line) {
                out.push('\n');
            }
        }
        out.push_str(line);
        previous = Some(line);
        blank = false;
    }
    out
}

fn continues_sentence(previous: &str, next: &str) -> bool {
    let previous = previous.trim();
    let next = next.trim();
    !previous.is_empty()
        && is_prose(previous)
        && is_prose(next)
        && !crate::booktext::ends_sentence(previous)
}

/// Prose has lowercase letters or CJK; an all-caps line is a heading or a log
/// marker and must not be folded into the surrounding paragraph.
fn is_prose(line: &str) -> bool {
    line.chars()
        .any(|c| c.is_lowercase() || crate::booktext::is_cjk(c))
}

/// `pdftotext` separates pages with a form feed; `pdf-extract` has no page
/// markers, but leaves a long run of blank lines where a page ended. Blank
/// lines *inside* a page are paragraph breaks and are preserved; a run of
/// three or more marks a page break.
fn split_pages(text: &str) -> Vec<Vec<String>> {
    if text.contains('\x0C') {
        return text
            .split('\x0C')
            .map(page_lines)
            .filter(|page| has_text(page))
            .collect();
    }
    let mut pages = Vec::new();
    let mut page: Vec<String> = Vec::new();
    let mut blanks = 0;
    for raw in text.split('\n') {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            blanks += 1;
            continue;
        }
        if blanks >= 3 {
            push_page(&mut pages, &mut page);
        } else if blanks > 0 {
            page.push(String::new());
        }
        blanks = 0;
        page.push(line.to_string());
    }
    push_page(&mut pages, &mut page);
    pages
}

fn page_lines(page: &str) -> Vec<String> {
    let mut lines: Vec<String> = page
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                line.trim_end().to_string()
            }
        })
        .collect();
    trim_blank_edges(&mut lines);
    lines
}

fn trim_blank_edges(lines: &mut Vec<String>) {
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
}

fn has_text(page: &[String]) -> bool {
    page.iter().any(|line| !line.trim().is_empty())
}

fn push_page(pages: &mut Vec<Vec<String>>, page: &mut Vec<String>) {
    trim_blank_edges(page);
    if has_text(page) {
        pages.push(std::mem::take(page));
    }
}

fn first_line(page: &[String]) -> Option<&String> {
    page.iter().find(|line| !line.trim().is_empty())
}

fn last_line(page: &[String]) -> Option<&String> {
    page.iter().rev().find(|line| !line.trim().is_empty())
}

fn remove_first_line(page: &mut Vec<String>) {
    if let Some(index) = page.iter().position(|line| !line.trim().is_empty()) {
        page.remove(index);
        trim_blank_edges(page);
    }
}

fn remove_last_line(page: &mut Vec<String>) {
    if let Some(index) = page.iter().rposition(|line| !line.trim().is_empty()) {
        page.remove(index);
        trim_blank_edges(page);
    }
}

/// Drop page-bottom footnotes from layout text. `pdftotext -layout` puts each
/// footnote marker (a bare number) at the left margin followed by its text.
/// Footnotes form the last blank-line-separated block of the page; the
/// topmost marker in that block starts the region to drop.
fn strip_footnotes(page: &mut Vec<String>) {
    let start = page
        .iter()
        .rposition(|line| line.trim().is_empty())
        .map(|index| index + 1)
        .unwrap_or(0);
    let block = &page[start..];
    let Some(marker) = block.iter().position(|line| is_footnote_marker(line)) else {
        return;
    };
    // A footnote marker has body text above it; a page number sits at the
    // top with nothing before it.
    if !page[..start + marker]
        .iter()
        .any(|line| !line.trim().is_empty())
    {
        return;
    }
    // A marker followed by sentence-case prose is a footnote; a numbered
    // heading ("1" then "HOW TO …") or a lone page number is not.
    let has_prose = block[marker + 1..]
        .iter()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.chars().any(|c| c.is_lowercase()));
    if !has_prose {
        return;
    }
    page.truncate(start + marker);
    trim_blank_edges(page);
}

fn is_footnote_marker(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && (line.chars().all(|c| c.is_ascii_digit()) && line.len() <= 3
            || matches!(line, "*" | "†" | "‡" | "§"))
}

/// A running header or footer repeats at the same edge of most pages. Drop
/// it; chapter headings are unique and stay.
fn strip_running_headers(pages: &mut [Vec<String>]) {
    if pages.len() < 8 {
        return;
    }
    let threshold = pages.len() / 2;
    let mut first = HashMap::new();
    let mut last = HashMap::new();
    for page in pages.iter() {
        if let Some(line) = first_line(page) {
            *first.entry(normalize_line(line)).or_insert(0) += 1;
        }
        if let Some(line) = last_line(page) {
            *last.entry(normalize_line(line)).or_insert(0) += 1;
        }
    }
    let headers: Vec<String> = first
        .into_iter()
        .filter(|(_, count)| *count > threshold)
        .map(|(line, _)| line)
        .collect();
    let footers: Vec<String> = last
        .into_iter()
        .filter(|(_, count)| *count > threshold)
        .map(|(line, _)| line)
        .collect();
    for page in pages.iter_mut() {
        if first_line(page).is_some_and(|line| headers.contains(&normalize_line(line))) {
            remove_first_line(page);
        }
        if last_line(page).is_some_and(|line| footers.contains(&normalize_line(line))) {
            remove_last_line(page);
        }
    }
}

fn normalize_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove a page number when most pages have a bare number at the same edge.
/// Scattered numbers in the body (footnote markers) are left alone.
fn strip_page_numbers(pages: &mut [Vec<String>]) {
    if pages.len() < 4 {
        return;
    }
    let first = pages
        .iter()
        .filter(|page| first_line(page).is_some_and(|line| is_page_number(line)))
        .count();
    let last = pages
        .iter()
        .filter(|page| last_line(page).is_some_and(|line| is_page_number(line)))
        .count();
    if first * 2 >= pages.len() {
        for page in pages.iter_mut() {
            if first_line(page).is_some_and(|line| is_page_number(line)) {
                remove_first_line(page);
            }
        }
    }
    if last * 2 >= pages.len() {
        for page in pages.iter_mut() {
            if last_line(page).is_some_and(|line| is_page_number(line)) {
                remove_last_line(page);
            }
        }
    }
}

fn is_page_number(line: &str) -> bool {
    let line = line.trim();
    let core =
        line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '.' | '·'));
    if core.is_empty() {
        return false;
    }
    if core.chars().all(|c| c.is_ascii_digit()) {
        return core.len() <= 4;
    }
    // Roman numerals (front matter is often numbered i, ii, iii …).
    let lower = core.to_ascii_lowercase();
    lower.len() <= 8 && lower.chars().all(|c| "ivxlcdm".contains(c))
}

/// Drop everything up to and including the printed table of contents. The
/// title/copyright pages come before it and acknowledgments may too; all are
/// front matter. The TOC may continue for a page or two of short entries.
fn drop_front_matter(pages: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let Some(start) = pages
        .iter()
        .take(20)
        .position(|page| page.iter().any(|line| is_toc_marker(line)))
    else {
        return pages;
    };
    let mut end = start;
    for (index, page) in pages.iter().enumerate().skip(start + 1).take(10) {
        if looks_like_toc_page(page) {
            end = index;
        } else {
            break;
        }
    }
    pages.into_iter().skip(end + 1).collect()
}

fn is_toc_marker(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    compact == "目录"
        || compact == "目錄"
        || compact == "目次"
        || lower == "contents"
        || lower == "tableofcontents"
}

/// A contents page is a list of short titles: no long prose lines. A page
/// that carries a chapter heading but no numbered entries is the first
/// content page (a part divider with its epigraph), not more contents.
fn looks_like_toc_page(page: &[String]) -> bool {
    let lines: Vec<&String> = page.iter().filter(|line| !line.trim().is_empty()).collect();
    if lines.len() < 3 {
        return false;
    }
    let long = lines
        .iter()
        .filter(|line| line.trim().chars().count() > 80)
        .count();
    if long * 4 >= lines.len() {
        return false;
    }
    // Contents entries come in two layouts: "12  The Return" on one line,
    // or the number and title in separate columns (common in TSV output,
    // where the number is a block of its own). Two bare numbers are enough
    // to recognize the latter.
    let entries = page.iter().filter(|line| has_toc_entry(line)).count();
    let bare_numbers = page.iter().filter(|line| is_bare_number(line)).count();
    if entries > 0 || bare_numbers >= 2 {
        return true;
    }
    !lines
        .iter()
        .any(|line| crate::booktext::chapter_heading(line).is_some())
}

/// "12  The Return" — the shape of a printed contents entry.
fn has_toc_entry(line: &str) -> bool {
    let line = line.trim();
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0
        && digits <= 3
        && line
            .chars()
            .nth(digits)
            .is_some_and(|c| c.is_whitespace() || matches!(c, '.' | '、' | ':' | '：'))
}

fn is_bare_number(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && line.len() <= 4 && line.chars().all(|c| c.is_ascii_digit())
}

/// A line that ends a hyphenated word ("informa-" / "tion") is joined. Only
/// a lowercase continuation is merged, so em-dashes and real compounds that
/// happen to end a line are left alone.
fn dehyphenate(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for raw in text.split('\n') {
        let line = raw.trim_end();
        match current.as_mut() {
            None => current = Some(line.to_string()),
            Some(buffer)
                if buffer.ends_with('-')
                    && line
                        .trim_start()
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_lowercase()) =>
            {
                buffer.pop();
                buffer.push_str(line.trim_start());
            }
            Some(_) => {
                out.push(current.take().expect("current line"));
                current = Some(line.to_string());
            }
        }
    }
    if let Some(buffer) = current {
        out.push(buffer);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, top: f64, height: f64) -> Word {
        placed_word(text, 0.0, top, height)
    }

    fn placed_word(text: &str, left: f64, top: f64, height: f64) -> Word {
        boxed_word(text, left, top, 0.0, height)
    }

    fn boxed_word(text: &str, left: f64, top: f64, width: f64, height: f64) -> Word {
        Word {
            left,
            top,
            width,
            height,
            text: text.to_string(),
        }
    }

    #[test]
    fn tsv_keeps_superscript_exponents_and_drops_reference_marks() {
        let words = vec![
            word("Thus", 100.0, 13.28),
            word("10", 100.0, 13.28),
            word("-43", 98.7, 8.83),
            word("is", 100.0, 13.28),
            word("0.0001,", 100.0, 13.28),
            word("or", 100.0, 13.28),
            word("second.", 100.0, 13.28),
            word("*", 98.7, 8.83),
        ];
        assert_eq!(line_text(&words), "Thus 10^-43 is 0.0001, or second.");
    }

    #[test]
    fn tsv_tells_exponents_from_footnote_numbers() {
        let exponent = vec![
            word("E=mc", 100.0, 13.28),
            word("2", 98.7, 8.83),
            word("and", 100.0, 13.28),
            word("km", 100.0, 13.28),
            word("3", 98.7, 8.83),
        ];
        assert_eq!(line_text(&exponent), "E=mc^2 and km^3");

        let reference = vec![
            word("Doppler", 100.0, 13.28),
            word("shift", 100.0, 13.28),
            word("5", 98.7, 8.83),
            word("—the", 100.0, 13.28),
        ];
        assert_eq!(line_text(&reference), "Doppler shift —the");
    }

    #[test]
    fn tsv_attaches_subscripts_and_ordinals() {
        let water = vec![
            word("H", 100.0, 13.28),
            word("2", 105.0, 8.83),
            word("O", 100.0, 13.28),
        ];
        assert_eq!(line_text(&water), "H2O");

        let ordinal = vec![word("4", 100.0, 13.28), word("th", 98.7, 8.83)];
        assert_eq!(line_text(&ordinal), "4th");
    }

    #[test]
    fn tsv_joins_cjk_without_spaces() {
        let words = vec![
            word("你", 100.0, 13.28),
            word("好", 100.0, 13.28),
            word("世界", 100.0, 13.28),
        ];
        assert_eq!(line_text(&words), "你好世界");
    }

    #[test]
    fn tsv_splits_a_page_block_at_indented_paragraph_starts() {
        let page = Page {
            height: 842.0,
            paragraphs: vec![Paragraph {
                top: 100.0,
                lines: vec![
                    Line {
                        words: vec![placed_word("Welcome.", 70.86, 100.0, 13.28)],
                    },
                    Line {
                        words: vec![placed_word("easy.", 70.86, 113.0, 13.28)],
                    },
                    Line {
                        words: vec![placed_word("To", 82.8, 126.0, 13.28)],
                    },
                    Line {
                        words: vec![placed_word("begin.", 70.86, 139.0, 13.28)],
                    },
                ],
            }],
        };
        let pages = reconstruct_pages(vec![page]);
        assert_eq!(
            pages,
            vec![vec![
                "Welcome.".to_string(),
                "easy.".to_string(),
                String::new(),
                "To".to_string(),
                "begin.".to_string(),
            ]]
        );
    }

    #[test]
    fn tsv_reads_columns_one_after_the_other() {
        let words = |text: &str, left: f64, top: f64| boxed_word(text, left, top, 200.0, 13.28);
        let page = Page {
            height: 842.0,
            paragraphs: vec![
                Paragraph {
                    top: 50.0,
                    lines: vec![Line {
                        words: vec![boxed_word("Title", 100.0, 50.0, 400.0, 13.28)],
                    }],
                },
                Paragraph {
                    top: 300.0,
                    lines: vec![
                        Line {
                            words: vec![words("L1", 60.0, 300.0)],
                        },
                        Line {
                            words: vec![words("L2", 60.0, 320.0)],
                        },
                        Line {
                            words: vec![words("L3", 60.0, 340.0)],
                        },
                        Line {
                            words: vec![words("R1", 320.0, 300.0)],
                        },
                        Line {
                            words: vec![words("R2", 320.0, 320.0)],
                        },
                        Line {
                            words: vec![words("R3", 320.0, 340.0)],
                        },
                    ],
                },
            ],
        };
        let pages = reconstruct_pages(vec![page]);
        assert_eq!(
            pages,
            vec![vec![
                "Title".to_string(),
                String::new(),
                "L1".to_string(),
                "L2".to_string(),
                "L3".to_string(),
                String::new(),
                "R1".to_string(),
                "R2".to_string(),
                "R3".to_string(),
            ]]
        );
    }

    #[test]
    fn tsv_keeps_figure_labels_in_the_right_column() {
        let text = |value: &str, left: f64, top: f64, width: f64| Line {
            words: vec![boxed_word(value, left, top, width, 13.28)],
        };
        let page = Page {
            height: 842.0,
            paragraphs: vec![Paragraph {
                top: 300.0,
                lines: vec![
                    text("L1", 60.0, 300.0, 200.0),
                    text("L2", 60.0, 320.0, 200.0),
                    text("L3", 60.0, 340.0, 200.0),
                    text("L4", 60.0, 360.0, 200.0),
                    text("F1", 320.0, 300.0, 20.0),
                    text("F2", 320.0, 320.0, 20.0),
                    text("F3", 320.0, 340.0, 20.0),
                    text("X", 480.0, 360.0, 20.0),
                ],
            }],
        };
        let pages = reconstruct_pages(vec![page]);
        assert_eq!(
            pages[0],
            vec!["L1", "L2", "L3", "L4", "", "F1", "F2", "F3", "", "X"]
        );
    }

    #[test]
    fn tsv_drops_repeated_page_footers_before_ordering() {
        let page = |number: &str| Page {
            height: 842.0,
            paragraphs: vec![
                Paragraph {
                    top: 300.0,
                    lines: vec![
                        Line {
                            words: vec![boxed_word("L1", 60.0, 300.0, 200.0, 13.28)],
                        },
                        Line {
                            words: vec![boxed_word("L2", 60.0, 320.0, 200.0, 13.28)],
                        },
                        Line {
                            words: vec![boxed_word("L3", 60.0, 340.0, 200.0, 13.28)],
                        },
                        Line {
                            words: vec![boxed_word("R1", 320.0, 300.0, 200.0, 13.28)],
                        },
                        Line {
                            words: vec![boxed_word("R2", 320.0, 320.0, 200.0, 13.28)],
                        },
                        Line {
                            words: vec![boxed_word("R3", 320.0, 340.0, 200.0, 13.28)],
                        },
                    ],
                },
                Paragraph {
                    top: 810.0,
                    lines: vec![Line {
                        words: vec![boxed_word("Version", 60.0, 810.0, 50.0, 13.28)],
                    }],
                },
                Paragraph {
                    top: 810.0,
                    lines: vec![Line {
                        words: vec![boxed_word(number, 320.0, 810.0, 20.0, 13.28)],
                    }],
                },
            ],
        };
        let pages = reconstruct_pages(vec![page("1"), page("2"), page("3")]);
        for page in &pages {
            assert!(!page.iter().any(|line| line.contains("Version")));
            assert!(!page.iter().any(|line| line == "1" || line == "2"));
        }
        assert_eq!(pages[0], vec!["L1", "L2", "L3", "", "R1", "R2", "R3"]);
    }

    #[test]
    fn tsv_drops_small_font_footnote_paragraphs() {
        let page = Page {
            height: 842.0,
            paragraphs: vec![
                Paragraph {
                    top: 100.0,
                    lines: vec![Line {
                        words: vec![
                            word("Body", 100.0, 13.28),
                            word("text", 100.0, 13.28),
                            word("here.", 100.0, 13.28),
                        ],
                    }],
                },
                Paragraph {
                    top: 700.0,
                    lines: vec![Line {
                        words: vec![word("*", 700.0, 9.96), word("Note", 700.0, 9.96)],
                    }],
                },
            ],
        };
        let pages = reconstruct_pages(vec![page]);
        assert_eq!(pages, vec![vec!["Body text here.".to_string()]]);
    }

    #[test]
    fn tsv_keeps_a_body_paragraph_at_the_page_bottom() {
        let page = Page {
            height: 842.0,
            paragraphs: vec![Paragraph {
                top: 700.0,
                lines: vec![Line {
                    words: vec![word("Body", 700.0, 13.28)],
                }],
            }],
        };
        let pages = reconstruct_pages(vec![page]);
        assert_eq!(pages, vec![vec!["Body".to_string()]]);
    }

    #[test]
    fn tsv_fields_are_parsed_into_pages() {
        let raw = concat!(
            "level\tpage_num\tpar_num\tblock_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n",
            "1\t1\t0\t0\t0\t0\t0\t0\t595\t842\t-1\t###PAGE###\n",
            "5\t1\t0\t0\t0\t0\t70\t100\t10\t13.28\t100\tHello\n",
            "5\t1\t0\t0\t0\t1\t90\t100\t10\t13.28\t100\tworld\n",
        );
        let pages = parse_tsv(raw);
        let reconstructed = reconstruct_pages(pages);
        assert_eq!(reconstructed, vec![vec!["Hello world".to_string()]]);
    }

    #[test]
    fn form_feeds_split_pages_and_page_numbers_are_dropped() {
        let mut text = String::new();
        for page in 1..=6 {
            text.push_str(&format!("{page}\nBody line for page {page}.\n"));
            text.push('\u{c}');
        }
        let cleaned = clean(&text, false, true);
        assert!(cleaned.contains("Body line for page 1."));
        assert!(cleaned.contains("Body line for page 6."));
        for page in 1..=6 {
            assert!(!cleaned.lines().any(|line| line.trim() == page.to_string()));
        }
    }

    #[test]
    fn running_headers_are_dropped_but_unique_headings_stay() {
        let mut pages = Vec::new();
        for index in 0..10 {
            pages.push(vec![
                "A SHORT HISTORY".to_string(),
                format!("Unique body {index}"),
            ]);
        }
        strip_running_headers(&mut pages);
        assert!(pages.iter().all(|page| page.len() == 1));
        assert_eq!(pages[0][0], "Unique body 0");
    }

    #[test]
    fn page_bottom_footnotes_are_removed() {
        let mut page = vec![
            "Body line one".to_string(),
            "  An indented paragraph start".to_string(),
            String::new(),
            "2".to_string(),
            "  A footnote explaining the previous page.".to_string(),
            "3".to_string(),
            "  A second footnote on the same page.".to_string(),
        ];
        strip_footnotes(&mut page);
        assert_eq!(page, vec!["Body line one", "  An indented paragraph start"]);
    }

    #[test]
    fn a_page_without_footnotes_is_unchanged() {
        let mut page = vec![
            "Body line one".to_string(),
            "  An indented paragraph start".to_string(),
        ];
        let before = page.clone();
        strip_footnotes(&mut page);
        assert_eq!(page, before);
    }

    #[test]
    fn front_matter_stops_after_the_contents_pages() {
        let pages = vec![
            vec!["A Short History".to_string()],
            vec![
                "CONTENTS".to_string(),
                "1  How to Build a Universe".to_string(),
            ],
            vec![
                "2  Welcome to the Solar System".to_string(),
                "3  The Reverend Evans's Universe".to_string(),
                "4  The Measure of Things".to_string(),
            ],
            vec![
                "INTRODUCTION".to_string(),
                "Welcome. And congratulations. I am delighted that you could make it.".to_string(),
            ],
        ];
        let kept = drop_front_matter(pages);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0][0], "INTRODUCTION");
    }

    #[test]
    fn split_column_chapter_headings_are_joined() {
        assert_eq!(
            merge_split_headings(vec!["28".to_string(), "THE MYSTERIOUS BIPED".to_string()]),
            vec!["28 THE MYSTERIOUS BIPED".to_string()]
        );
        assert_eq!(
            merge_split_headings(vec!["28".to_string(), "Just before Christmas".to_string()]),
            vec!["28".to_string(), "Just before Christmas".to_string()]
        );
        assert_eq!(
            merge_split_headings(vec!["1".to_string(), "Introduction".to_string()]),
            vec!["Introduction".to_string()]
        );
    }

    #[test]
    fn front_matter_handles_contents_with_separate_number_columns() {
        let pages = vec![
            vec![
                "CONTENTS".to_string(),
                "PART I".to_string(),
                "1".to_string(),
                "How to Build a Universe".to_string(),
            ],
            vec![
                "PART VI".to_string(),
                "THE ROAD TO US".to_string(),
                "27".to_string(),
                "Ice Time".to_string(),
                "28".to_string(),
                "The Mysterious Biped".to_string(),
                "NOTES".to_string(),
            ],
            vec![
                "INTRODUCTION".to_string(),
                "Welcome. And congratulations.".to_string(),
            ],
        ];
        let kept = drop_front_matter(pages);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0][0], "INTRODUCTION");
    }

    #[test]
    fn hyphenated_line_breaks_are_rejoined() {
        let text = "This is an informa-\ntion desk.\n\nA charge-coupled device.";
        assert_eq!(
            dehyphenate(text),
            "This is an information desk.\n\nA charge-coupled device."
        );
    }

    #[test]
    fn blank_line_runs_split_pages_without_form_feeds() {
        let text = "Page one\nline two\n\n\n\n\nPage two\nline two";
        let pages = split_pages(text);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0][0], "Page one");
        assert_eq!(pages[1][0], "Page two");
    }

    #[test]
    fn paragraph_breaks_inside_a_page_are_kept() {
        let text = "First paragraph\n\nSecond paragraph\n\x0CNext page";
        let pages = split_pages(text);
        assert_eq!(pages[0], vec!["First paragraph", "", "Second paragraph"]);
        assert_eq!(pages[1], vec!["Next page"]);
    }

    #[test]
    fn a_sentence_split_by_a_page_break_stays_one_paragraph() {
        let pages = vec![
            vec!["In fact, there were Ares 3 supplies en route to Mars while the Ares".into()],
            vec!["2 crew were on their way home.".into()],
        ];
        assert_eq!(
            join_pages(&pages),
            "In fact, there were Ares 3 supplies en route to Mars while the Ares\n2 crew were on their way home."
        );
    }

    #[test]
    fn a_page_break_after_a_sentence_stays_a_paragraph_break() {
        let pages = vec![
            vec!["The first paragraph ends here.".into()],
            vec!["The second paragraph starts here.".into()],
        ];
        assert_eq!(
            join_pages(&pages),
            "The first paragraph ends here.\n\nThe second paragraph starts here."
        );
    }

    #[test]
    fn a_heading_at_a_page_edge_is_not_joined_to_the_body() {
        let pages = vec![
            vec!["LOG ENTRY: SOL 6".into()],
            vec!["I'm pretty much screwed.".into()],
        ];
        assert_eq!(
            join_pages(&pages),
            "LOG ENTRY: SOL 6\n\nI'm pretty much screwed."
        );
    }

    #[test]
    fn a_heading_after_an_unfinished_line_is_not_folded_in() {
        let text =
            "I stopped in the middle of a sentence\n\nLOG ENTRY: SOL 70\n\nThe next paragraph.";
        assert_eq!(
            repair_mid_sentence_breaks(text),
            "I stopped in the middle of a sentence\n\nLOG ENTRY: SOL 70\n\nThe next paragraph."
        );
    }

    #[test]
    fn a_layout_gap_inside_a_sentence_is_repaired() {
        let text = "The most important piece of the advance supplies, of course, was the\n\nMAV. The “Mars Ascent Vehicle.”";
        assert_eq!(
            repair_mid_sentence_breaks(text),
            "The most important piece of the advance supplies, of course, was the\nMAV. The “Mars Ascent Vehicle.”"
        );
    }

    #[test]
    fn a_chinese_sentence_split_by_a_page_break_is_rejoined() {
        let pages = vec![
            vec!["他站在门口，看着远处的".into()],
            vec!["群山一言不发。".into()],
        ];
        assert_eq!(join_pages(&pages), "他站在门口，看着远处的\n群山一言不发。");
    }
}
