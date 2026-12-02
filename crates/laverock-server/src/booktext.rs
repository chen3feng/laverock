//! Plain-text import for audiobooks.
//!
//! A novel is split into chapters at recognizable headings ("第一章",
//! "Chapter 12", "序章", …) and each non-empty line becomes one speech
//! segment. Very long paragraphs are cut at sentence boundaries so a
//! single segment stays a reasonable size for per-segment voices, trim and
//! preview.
//!
//! The parser is deliberately format-agnostic: PDF/EPUB import can feed the
//! same extracted text here once those formats are supported.

use serde::{Deserialize, Serialize};

/// Largest text accepted by the parse endpoint. A typical novel is a few
/// MB; this leaves room for very long web serials.
pub const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;
/// Soft cap for one segment. Longer paragraphs are split at sentence ends.
const MAX_SEGMENT_CHARS: usize = 600;
/// Headings are short; this keeps a paragraph that happens to start with
/// "第一章" from being mistaken for one.
const MAX_HEADING_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedChapter {
    pub title: String,
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedBook {
    pub title: String,
    pub chapters: Vec<ParsedChapter>,
    /// Total number of segments across all chapters.
    pub segments: usize,
}

/// Split `text` into chapters and segments. `fallback_title` (usually the
/// file stem) titles the implicit chapter before the first heading and the
/// book itself. `skip_front_matter` drops a title page and a printed table
/// of contents so the narration starts with the first real chapter.
pub fn parse(text: &str, fallback_title: &str, skip_front_matter: bool) -> ParsedBook {
    let title = clean_title(fallback_title);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').map(str::trim).collect();
    let toc_index = if skip_front_matter {
        lines.iter().take(80).position(|line| is_toc_marker(line))
    } else {
        None
    };
    let mut in_toc = false;
    let mut chapters = Vec::new();
    let mut current_title = title.clone();
    let mut current_segments = Vec::new();

    for (index, line) in lines.iter().copied().enumerate() {
        if line.is_empty() {
            continue;
        }
        if Some(index) == toc_index {
            in_toc = true;
            continue;
        }
        if in_toc {
            if let Some(heading) = chapter_heading(line) {
                in_toc = false;
                flush(&mut chapters, &mut current_title, &mut current_segments);
                current_title = heading;
                continue;
            }
            // Skip the numbered entries; a line that is neither an entry nor
            // a heading ends the table and is real content.
            if is_toc_entry(line) {
                continue;
            }
            in_toc = false;
        }
        if toc_index.is_some_and(|toc| index < toc) && is_title_page_line(line) {
            continue;
        }
        if let Some(heading) = chapter_heading(line) {
            flush(&mut chapters, &mut current_title, &mut current_segments);
            current_title = heading;
            continue;
        }
        current_segments.extend(split_paragraph(line));
    }
    flush(&mut chapters, &mut current_title, &mut current_segments);

    let segments = chapters.iter().map(|chapter| chapter.segments.len()).sum();
    ParsedBook {
        title,
        chapters,
        segments,
    }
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

/// "01 龙床惊变", "1. 初见", "2、再会" — the shape of a printed contents list.
fn is_toc_entry(line: &str) -> bool {
    let mut chars = line.chars().peekable();
    let mut digits = 0;
    while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
        digits += 1;
        chars.next();
    }
    if digits == 0 || digits > 3 {
        return false;
    }
    chars.peek().is_some_and(|c| {
        c.is_whitespace() || matches!(c, '.' | '、' | '．' | ':' | '：' | ')' | '）')
    })
}

/// A title page line: short and not a sentence. Only used before a detected
/// table of contents, so a real opening paragraph is not dropped.
fn is_title_page_line(line: &str) -> bool {
    line.chars().count() <= 40
        && !line
            .chars()
            .any(|c| matches!(c, '。' | '！' | '？' | '!' | '?'))
}

fn flush(chapters: &mut Vec<ParsedChapter>, title: &mut String, segments: &mut Vec<String>) {
    if segments.is_empty() {
        title.clear();
        return;
    }
    chapters.push(ParsedChapter {
        title: std::mem::take(title),
        segments: std::mem::take(segments),
    });
}

fn clean_title(raw: &str) -> String {
    raw.trim().chars().take(200).collect()
}

/// A line that starts a new chapter. The whole trimmed line becomes the
/// chapter title.
fn chapter_heading(line: &str) -> Option<String> {
    if line.chars().count() > MAX_HEADING_CHARS {
        return None;
    }
    let recognized =
        chinese_numbered_heading(line) || special_heading(line) || english_heading(line);
    recognized.then(|| line.to_string())
}

/// "第一章", "第 12 回", "第001章 初见" and similar.
fn chinese_numbered_heading(line: &str) -> bool {
    // A paragraph that merely starts with "第一章" usually runs on with a
    // comma or full stop; headings do not.
    if line.contains('，') || line.contains('。') {
        return false;
    }
    let mut chars = line.chars().peekable();
    if chars.next() != Some('第') {
        return false;
    }
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
    let mut numerals = 0;
    while let Some(c) = chars.peek().copied() {
        if c.is_ascii_digit() || is_chinese_numeral(c) {
            numerals += 1;
            chars.next();
        } else {
            break;
        }
    }
    if numerals == 0 {
        return false;
    }
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
    chars.peek().is_some_and(|c| "章回节卷部篇集".contains(*c))
}

fn is_chinese_numeral(c: char) -> bool {
    matches!(
        c,
        '零' | '〇'
            | '一'
            | '二'
            | '三'
            | '四'
            | '五'
            | '六'
            | '七'
            | '八'
            | '九'
            | '十'
            | '百'
            | '千'
            | '万'
            | '两'
            | '廿'
            | '卅'
    )
}

/// Front/back matter such as "序章", "楔子" or "番外 1".
fn special_heading(line: &str) -> bool {
    const KEYWORDS: [&str; 13] = [
        "序章",
        "楔子",
        "前言",
        "序言",
        "后记",
        "尾声",
        "终章",
        "番外",
        "番外篇",
        "正文",
        "引子",
        "附录",
        "致谢",
    ];
    KEYWORDS.iter().any(|keyword| {
        line == *keyword
            || line.strip_prefix(keyword).is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || "：:、.．-—·".contains(c))
            })
    })
}

/// "Chapter 12", "PART IV", "Prologue", "Epilogue", …
fn english_heading(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for keyword in ["chapter", "part"] {
        if let Some(rest) = lower.strip_prefix(keyword) {
            let rest = rest.trim_start();
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !token.is_empty()
                && token
                    .chars()
                    .all(|c| c.is_ascii_digit() || "ivxlcdm".contains(c))
            {
                return true;
            }
        }
    }
    const KEYWORDS: [&str; 6] = [
        "prologue",
        "epilogue",
        "preface",
        "introduction",
        "afterword",
        "interlude",
    ];
    KEYWORDS.iter().any(|keyword| {
        lower == *keyword
            || lower.strip_prefix(keyword).is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || ":.-—".contains(c))
            })
    })
}

/// One line may hold several sentences. Keep short lines whole; cut long
/// ones at the last sentence end before the cap, or hard-cut when there is
/// no punctuation at all.
fn split_paragraph(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= MAX_SEGMENT_CHARS {
        return vec![line.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        if chars.len() - start <= MAX_SEGMENT_CHARS {
            push_piece(&mut out, &chars[start..]);
            break;
        }
        let limit = start + MAX_SEGMENT_CHARS;
        let mut cut = None;
        for index in (start..limit).rev() {
            if sentence_end(&chars, index) {
                let mut end = index + 1;
                while end < chars.len() && is_closing(chars[end]) {
                    end += 1;
                }
                cut = Some(end);
                break;
            }
        }
        let end = cut.unwrap_or(limit);
        push_piece(&mut out, &chars[start..end]);
        start = end;
    }
    out
}

fn push_piece(out: &mut Vec<String>, chars: &[char]) {
    let piece: String = chars.iter().collect::<String>().trim().to_string();
    if !piece.is_empty() {
        out.push(piece);
    }
}

fn sentence_end(chars: &[char], index: usize) -> bool {
    match chars[index] {
        '。' | '！' | '？' | '!' | '?' | '…' | '；' | ';' => true,
        // A Latin full stop only counts when it ends a word, so "e.g." and
        // decimals are less likely to become split points.
        '.' => chars.get(index + 1).is_none_or(|next| next.is_whitespace()),
        _ => false,
    }
}

fn is_closing(c: char) -> bool {
    matches!(
        c,
        '”' | '’' | '」' | '』' | '）' | ')' | '】' | ']' | '》' | '〉' | '"' | '\''
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(book: &ParsedBook) -> Vec<Vec<&str>> {
        book.chapters
            .iter()
            .map(|chapter| chapter.segments.iter().map(String::as_str).collect())
            .collect()
    }

    /// Most tests import everything; front-matter skipping has its own test.
    fn parse(text: &str, title: &str) -> ParsedBook {
        super::parse(text, title, false)
    }

    #[test]
    fn skips_title_page_and_toc_when_requested() {
        let text = "书名\n——副标题——\n历史 · 穿越\n目录\n01 龙床惊变　惊梦\n02 绝境盘点　算局\n第一章　龙床惊变\n正文。";
        let book = super::parse(text, "Book", true);
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(book.chapters[0].title, "第一章　龙床惊变");
        assert_eq!(book.chapters[0].segments, vec!["正文。"]);

        let all = parse(text, "Book");
        assert_eq!(all.chapters.len(), 2);
        assert!(all.chapters[0].segments.iter().any(|line| line == "目录"));
    }

    #[test]
    fn groups_chinese_chapters_and_paragraphs() {
        let book = parse(
            "第一章 初见\n第一段。\n第二段。\n\n第二章 再会\n第三段。",
            "Book",
        );
        assert_eq!(book.title, "Book");
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[0].title, "第一章 初见");
        assert_eq!(book.chapters[1].title, "第二章 再会");
        assert_eq!(
            texts(&book),
            vec![vec!["第一段。", "第二段。"], vec!["第三段。"]]
        );
        assert_eq!(book.segments, 3);
    }

    #[test]
    fn text_before_the_first_heading_keeps_the_fallback_title() {
        let book = parse("版权信息\n第一章 开始\n正文。", "Novel");
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[0].title, "Novel");
        assert_eq!(book.chapters[0].segments, vec!["版权信息"]);
        assert_eq!(book.chapters[1].title, "第一章 开始");
    }

    #[test]
    fn recognizes_front_matter_and_english_headings() {
        for heading in [
            "序章",
            "楔子 一",
            "番外篇 1",
            "Chapter 12: The Return",
            "PART IV",
            "Prologue",
            "Epilogue",
        ] {
            assert!(
                chapter_heading(heading).is_some(),
                "{heading} should be a heading"
            );
        }
        assert!(chapter_heading("第一章的内容其实很长，并不是标题").is_none());
        assert!(chapter_heading("chapter books are fun to read").is_none());
    }

    #[test]
    fn empty_headings_are_skipped_but_content_is_kept() {
        let book = parse("第一章\n第二章\n正文。", "Book");
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(book.chapters[0].title, "第二章");
        assert_eq!(book.chapters[0].segments, vec!["正文。"]);
    }

    #[test]
    fn splits_long_paragraphs_at_sentence_ends() {
        let long = format!("{}{}", "这是第一句。".repeat(120), "结尾。");
        let pieces = split_paragraph(&long);
        assert!(pieces.len() > 1);
        assert!(pieces
            .iter()
            .all(|piece| piece.chars().count() <= MAX_SEGMENT_CHARS));
        assert_eq!(pieces.concat(), long);
    }

    #[test]
    fn hard_splits_a_sentence_without_punctuation() {
        let long = "字".repeat(MAX_SEGMENT_CHARS * 2 + 10);
        let pieces = split_paragraph(&long);
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces.concat(), long);
    }

    #[test]
    fn handles_crlf_and_blank_lines() {
        let book = parse("第一章\r\n\r\n第一段。\r\n\r\n第二段。\r\n", "Book");
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(book.chapters[0].segments, vec!["第一段。", "第二段。"]);
    }

    #[test]
    fn a_book_without_headings_is_one_chapter() {
        let book = parse("第一段。\n第二段。", "Short Story");
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(book.chapters[0].title, "Short Story");
        assert_eq!(book.segments, 2);
    }

    #[test]
    fn empty_input_has_no_chapters() {
        let book = parse(" \n\n \t\n", "Book");
        assert!(book.chapters.is_empty());
        assert_eq!(book.segments, 0);
    }
}
