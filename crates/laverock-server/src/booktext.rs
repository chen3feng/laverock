//! Plain-text import for audiobooks.
//!
//! A novel is split into chapters at recognizable headings ("第一章",
//! "Chapter 12", "序章", …). Blank lines separate paragraphs; inside a
//! paragraph, hard-wrapped lines are joined back together before the text
//! is cut into speech segments at sentence boundaries. Without that reflow
//! a DJVU/Project Gutenberg text — wrapped at ~100 columns — becomes one
//! segment per printed line, with pauses and intonation breaks in the middle
//! of sentences and words. Very long paragraphs are still cut at sentence
//! boundaries so a single segment stays a reasonable size for per-segment
//! voices, trim and preview.
//!
//! The parser is deliberately format-agnostic: PDF/EPUB import can feed the
//! same extracted text here once those formats are supported.

use serde::{Deserialize, Serialize};

/// Largest text accepted by the parse endpoint. A typical novel is a few
/// MB; this leaves room for very long web serials.
pub const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;
/// Soft cap for one segment. Longer paragraphs are split at sentence ends.
const MAX_SEGMENT_CHARS: usize = 1000;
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
    let mut block: Vec<&str> = Vec::new();
    // The paragraph being assembled. It survives blank lines because a page
    // break can leave the rest of a sentence starting a new block.
    let mut pending = String::new();
    let mut previous_line: Option<&str> = None;
    let mut previous_was_heading = false;

    for (index, line) in lines.iter().copied().enumerate() {
        if line.is_empty() {
            flush_block(&mut block, &mut pending, &mut current_segments);
            continue;
        }
        let previous = previous_line.replace(line);
        let previous_heading = std::mem::take(&mut previous_was_heading);
        if Some(index) == toc_index {
            in_toc = true;
            flush_block(&mut block, &mut pending, &mut current_segments);
            finish_pending(&mut pending, &mut current_segments);
            continue;
        }
        if in_toc {
            if let Some(heading) = chapter_heading(line) {
                in_toc = false;
                flush_block(&mut block, &mut pending, &mut current_segments);
                finish_pending(&mut pending, &mut current_segments);
                flush(&mut chapters, &mut current_title, &mut current_segments);
                current_title = heading;
                previous_was_heading = true;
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
            if !is_numbered_list_continuation(line, previous, previous_heading) {
                flush_block(&mut block, &mut pending, &mut current_segments);
                finish_pending(&mut pending, &mut current_segments);
                flush(&mut chapters, &mut current_title, &mut current_segments);
                current_title = heading;
                previous_was_heading = true;
                continue;
            }
        }
        block.push(line);
    }
    flush_block(&mut block, &mut pending, &mut current_segments);
    finish_pending(&mut pending, &mut current_segments);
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

/// Turn the accumulated lines of one blank-line-separated block into
/// paragraphs. A hard-wrapped block is reflowed into a single paragraph;
/// otherwise each line is already its own paragraph.
fn flush_block(block: &mut Vec<&str>, pending: &mut String, segments: &mut Vec<String>) {
    if block.is_empty() {
        return;
    }
    if should_reflow(block) {
        let text = reflow(block);
        push_paragraph(pending, segments, &text);
    } else {
        for line in block.iter() {
            push_paragraph(pending, segments, line);
        }
    }
    block.clear();
}

/// Add a paragraph to the one being assembled. A block that starts in lower
/// case continues the previous paragraph — a page break in the source left
/// the rest of a sentence after a blank line.
fn push_paragraph(pending: &mut String, segments: &mut Vec<String>, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if pending.is_empty() {
        pending.push_str(text);
        return;
    }
    if text.starts_with(|c: char| c.is_ascii_lowercase()) {
        join_text(pending, text);
    } else {
        segments.extend(split_paragraph(pending));
        pending.clear();
        pending.push_str(text);
    }
}

fn finish_pending(pending: &mut String, segments: &mut Vec<String>) {
    if !pending.is_empty() {
        segments.extend(split_paragraph(pending));
        pending.clear();
    }
}

/// Hard-wrapped prose breaks mid-sentence on its lines and has at least one
/// line at the wrap width. Standalone paragraph lines (Chinese web novels,
/// dialogue) end with sentence punctuation, and headings/metadata are short.
fn should_reflow(lines: &[&str]) -> bool {
    if lines.len() < 2 {
        return false;
    }
    let longest = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    if longest < 30 {
        return false;
    }
    // The last line of a wrapped paragraph usually ends the sentence; a
    // break anywhere before it means the line was wrapped, not a paragraph.
    let body = &lines[..lines.len() - 1];
    body.iter().any(|line| !ends_sentence(line))
}

pub(crate) fn ends_sentence(line: &str) -> bool {
    let mut chars = line.trim_end().chars().rev();
    let mut last = match chars.next() {
        Some(c) => c,
        None => return false,
    };
    while is_closing(last) {
        last = match chars.next() {
            Some(c) => c,
            None => return false,
        };
    }
    matches!(
        last,
        '。' | '！' | '？' | '!' | '?' | '…' | '；' | ';' | '.'
    )
}

/// Join hard-wrapped lines back into one paragraph. CJK lines join without a
/// space; a word hyphenated across the break is rejoined ("constric-" +
/// "tor" → "constrictor") unless the hyphen is part of a compound
/// ("grown-" + "ups" → "grown-ups").
fn reflow(lines: &[&str]) -> String {
    let mut out = String::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(line);
        } else {
            join_text(&mut out, line);
        }
    }
    out
}

/// Append `line` to `out` the way the two printed lines were split: CJK
/// joins without a space, a word hyphenated across the break is rejoined
/// ("constric-" + "tor" → "constrictor") unless the hyphen belongs to a
/// compound ("grown-" + "ups" → "grown-ups"), and everything else gets one
/// space.
fn join_text(out: &mut String, line: &str) {
    let prev = out.chars().last().expect("output is not empty");
    let next = line.chars().next().expect("line is not empty");
    if prev == '-' && next.is_lowercase() {
        let fragment = out
            .trim_end_matches('-')
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric())
            .count();
        if fragment >= 7 {
            out.pop();
        }
        out.push_str(line);
    } else if is_cjk(prev) && is_cjk(next) {
        out.push_str(line);
    } else {
        out.push(' ');
        out.push_str(line);
    }
}

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
    )
}

/// A line that starts a new chapter. The whole trimmed line becomes the
/// chapter title.
pub(crate) fn chapter_heading(line: &str) -> Option<String> {
    let line = line.trim();
    if line.chars().count() > MAX_HEADING_CHARS {
        return None;
    }
    let recognized = chinese_numbered_heading(line)
        || special_heading(line)
        || english_heading(line)
        || numbered_title_heading(line);
    recognized.then(|| collapse_heading_spaces(line))
}

/// A table row such as "3. CAS" below "2. Add Fetch" is a numbered list item,
/// not a chapter heading. Suppress only a short all-caps abbreviation after a
/// prose-like numbered item, so a real "3. THE RETURN" still starts a chapter.
fn is_numbered_list_continuation(
    line: &str,
    previous: Option<&str>,
    previous_was_heading: bool,
) -> bool {
    if previous_was_heading {
        return false;
    }
    let Some((number, title)) = split_numbered(line) else {
        return false;
    };
    let Some((previous_number, previous_title)) = previous.and_then(split_numbered) else {
        return false;
    };
    if previous_number.checked_add(1) != Some(number) {
        return false;
    }
    if !previous_title.chars().any(|c| c.is_lowercase()) {
        return false;
    }
    let title = title.trim();
    let word = title.trim_matches(|c: char| !c.is_alphabetic());
    !title.contains(char::is_whitespace)
        && (2..=4).contains(&word.chars().count())
        && word.chars().all(char::is_uppercase)
}

/// Split "12. TITLE" or "3 CAS" into the number and the title. A bare number
/// and a number followed by punctuation that is not a separator do not match.
fn split_numbered(line: &str) -> Option<(u32, &str)> {
    let line = line.trim_start();
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let number = line[..digits].parse::<u32>().ok()?;
    let rest = &line[digits..];
    if !rest
        .chars()
        .next()
        .is_some_and(|c| c.is_whitespace() || ".、:：-—–".contains(c))
    {
        return None;
    }
    let title = rest.trim_start_matches(|c: char| c.is_whitespace() || ".、:：-—–".contains(c));
    if title.is_empty() {
        return None;
    }
    Some((number, title))
}

/// PDF extraction often leaves a wide gap between a chapter number and its
/// title ("PART I       LOST IN THE COSMOS"). Collapse runs of ASCII spaces
/// for display; a single ideographic space in Chinese headings is kept.
fn collapse_heading_spaces(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_space = false;
    for c in line.trim().chars() {
        if c == ' ' || c == '\t' {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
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

/// "1   HOW TO BUILD A UNIVERSE", "12. THE RETURN" — a chapter number
/// followed by an uppercase title, as many print books and PDFs set it.
///
/// The uppercase title is what separates a heading from a footnote or a
/// body line that merely starts with a number ("1 The notable exception…",
/// "1,000 miles an hour…").
fn numbered_title_heading(line: &str) -> bool {
    let mut parts = line.splitn(2, char::is_whitespace);
    let number = parts
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', '、', ':', '：']);
    if number.is_empty() || number.len() > 3 || !number.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if number.parse::<u32>().is_err() {
        return false;
    }
    let title = parts.next().unwrap_or("").trim();
    let title = title.trim_start_matches(|c: char| c.is_whitespace() || ".、:：-—–".contains(c));
    if title.chars().count() > MAX_HEADING_CHARS
        || title.chars().any(|c| matches!(c, '。' | '，' | ';' | '；'))
    {
        return false;
    }
    let letters: Vec<char> = title.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 3 {
        return false;
    }
    // A title contains at least one real word. Without this, a table row such
    // as "1 0x 7FF000000 D" (hex digits read as uppercase letters) or
    // "0 1RC 2RC …" looks like a numbered heading.
    if !title.split_whitespace().any(|word| {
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

/// Text a speech engine can actually voice: at least one letter, digit or
/// CJK character. A paragraph of punctuation only ("……", "——", "***") marks
/// a pause in the source; sending it to a TTS model makes the model invent
/// unrelated speech, so it never becomes a segment.
fn is_speakable(text: &str) -> bool {
    text.chars().any(|c| c.is_alphanumeric() || is_cjk(c))
}

/// One line may hold several sentences. Keep short lines whole; cut long
/// ones at the last sentence end before the cap, or hard-cut when there is
/// no punctuation at all.
fn split_paragraph(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= MAX_SEGMENT_CHARS {
        return if is_speakable(line) {
            vec![line.to_string()]
        } else {
            Vec::new()
        };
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
    if !piece.is_empty() && is_speakable(&piece) {
        out.push(piece);
    }
}

fn sentence_end(chars: &[char], index: usize) -> bool {
    match chars[index] {
        '。' | '！' | '？' | '!' | '?' | '…' | '；' | ';' => true,
        // A Latin full stop only counts when it ends a word, so "e.g." and
        // decimals are less likely to become split points. A closing quote
        // after the stop ("...sickly.”") still ends the sentence.
        '.' => {
            let mut next = index + 1;
            while next < chars.len() && is_closing(chars[next]) {
                next += 1;
            }
            next >= chars.len() || chars[next].is_whitespace()
        }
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
    fn punctuation_only_paragraphs_are_not_segments() {
        let book = parse("第一段。\n\n……\n\n第二段。\n\n——\n\n***", "Book");
        assert_eq!(texts(&book), vec![vec!["第一段。", "第二段。"]]);
        assert_eq!(book.segments, 2);
    }

    #[test]
    fn ellipsis_inside_a_sentence_is_kept() {
        let book = parse("他说……然后走了。\n\n1984 年。", "Book");
        assert_eq!(texts(&book), vec![vec!["他说……然后走了。", "1984 年。"]]);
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
    fn recognizes_numbered_uppercase_headings() {
        for heading in [
            "1   HOW TO BUILD A UNIVERSE",
            "4    THE MEASURE OF THINGS",
            "12. THE RETURN",
            "3: THE LONG NIGHT",
            "13 BANG!",
            "30 GOOD-BYE",
        ] {
            assert!(
                chapter_heading(heading).is_some(),
                "{heading} should be a heading"
            );
        }
        for line in [
            "1 The notable exception being the Tyrannosaurus rex.",
            "1,000 miles an hour at the equator",
            "1984",
            "1 lowercase title",
            "1 0x 7FF000000 D",
            "0 1RC 2RC 3RC 4RC 5RC 6RC 7RC 8RC 9RC",
        ] {
            assert!(
                chapter_heading(line).is_none(),
                "{line} should not be a heading"
            );
        }
        assert_eq!(
            chapter_heading("1   HOW TO BUILD A UNIVERSE").as_deref(),
            Some("1 HOW TO BUILD A UNIVERSE")
        );
    }

    #[test]
    fn a_table_list_item_is_not_a_chapter_heading() {
        let book = parse("1. Exchange Add\n2. Add Fetch\n\n3. CAS\n\n0.23s\n", "Book");
        assert_eq!(book.chapters.len(), 1);

        let book = parse(
            "1. Exchange Add\n2. Add Fetch\n\n3. THE RETURN\n\nBody text.\n",
            "Book",
        );
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[1].title, "3. THE RETURN");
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
        let long = format!(
            "{}{}",
            "这是第一句。".repeat(MAX_SEGMENT_CHARS / 6 + 2),
            "结尾。"
        );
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

    #[test]
    fn rejoins_a_sentence_broken_by_a_blank_line() {
        let book = parse(
            "“Once upon a time there was a little prince who lived on a planet that was scarcely any bigger\n\nthan himself, and who had need of a sheep...”",
            "Book",
        );
        assert_eq!(
            book.chapters[0].segments,
            vec!["“Once upon a time there was a little prince who lived on a planet that was scarcely any bigger than himself, and who had need of a sheep...”"]
        );
    }

    #[test]
    fn a_full_stop_before_a_closing_quote_ends_a_sentence() {
        let chars: Vec<char> = "sickly.” Make".chars().collect();
        assert!(sentence_end(&chars, 6));
        let chars: Vec<char> = "e.g. a word".chars().collect();
        assert!(!sentence_end(&chars, 1));
    }

    #[test]
    fn reflows_hard_wrapped_paragraphs() {
        let book = parse(
            "Once when I was six years old I saw a magnificent picture in a book, called True Stories from\n\
             Nature, about the primeval forest. It was a picture of a boa constrictor in the act of swallowing an\n\
             animal. Here is a copy of the drawing.\n\n\
             In the book it said: “Boa constrictors swallow their prey whole.”",
            "Book",
        );
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(
            book.chapters[0].segments,
            vec![
                "Once when I was six years old I saw a magnificent picture in a book, called True Stories from Nature, about the primeval forest. It was a picture of a boa constrictor in the act of swallowing an animal. Here is a copy of the drawing.",
                "In the book it said: “Boa constrictors swallow their prey whole.”",
            ]
        );
    }

    #[test]
    fn keeps_standalone_paragraph_lines_separate() {
        // Chinese web novels put one paragraph per line with no blank lines.
        let book = parse("第一段。\n第二段。\n第三段。", "Book");
        assert_eq!(
            book.chapters[0].segments,
            vec!["第一段。", "第二段。", "第三段。"]
        );
    }

    #[test]
    fn does_not_merge_long_lines_that_end_a_sentence() {
        let first = "这是一段很长的文字，用于测试段落边界是否会被错误地合并在一起。".repeat(2);
        let second = "这是另一段同样很长的文字，也应该保持为独立的一段。".repeat(2);
        let book = parse(&format!("{first}\n{second}"), "Book");
        assert_eq!(book.chapters[0].segments, vec![first, second]);
    }

    #[test]
    fn joins_hyphenated_words_at_line_breaks() {
        let book = parse(
            "But since the grown-\nups were not able to understand it, they always need to have things explained.",
            "Book",
        );
        assert_eq!(
            book.chapters[0].segments,
            vec!["But since the grown-ups were not able to understand it, they always need to have things explained."]
        );
    }

    #[test]
    fn rejoins_a_word_split_across_lines() {
        let book = parse(
            "It was a picture of a boa constric-\ntor in the act of swallowing an animal.",
            "Book",
        );
        assert_eq!(
            book.chapters[0].segments,
            vec!["It was a picture of a boa constrictor in the act of swallowing an animal."]
        );
    }

    #[test]
    fn joins_wrapped_cjk_lines_without_spaces() {
        let book = parse(
            "键盘敲击的哒哒声在晚上十点显得格外刺耳。周明揉了揉布满血丝的眼睛，屏幕上的代码像一群\n扭曲的蚂蚁，在他模糊的视野里爬行。",
            "Book",
        );
        assert_eq!(
            book.chapters[0].segments,
            vec!["键盘敲击的哒哒声在晚上十点显得格外刺耳。周明揉了揉布满血丝的眼睛，屏幕上的代码像一群扭曲的蚂蚁，在他模糊的视野里爬行。"]
        );
    }
}
