//! Spoken-form normalization for text sent to speech engines.
//!
//! Several clone engines read ASCII digits with a Chinese frontend even when
//! the surrounding sentence is English. With a 29 s 豆包 reference,
//! "650,000 hours" came out as "六十五万 hours" on Qwen3-TTS, CosyVoice and
//! Chatterbox; `language=en` does not change it. Spelling the number out in
//! English bypasses the engine's number frontend entirely.
//!
//! Only Latin-dominant text is rewritten: Chinese engines read digits
//! correctly, and expanding numbers there would be wrong.

use std::borrow::Cow;

/// Rewrite ASCII numbers in Latin-script text as English words.
///
/// Returns the input untouched when it has no ASCII digits or when CJK
/// characters outnumber Latin letters.
pub fn expand_english_numbers(text: &str) -> Cow<'_, str> {
    if !text.bytes().any(|b| b.is_ascii_digit()) {
        return Cow::Borrowed(text);
    }
    let (mut cjk, mut latin) = (0usize, 0usize);
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else if c.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    if latin == 0 || cjk >= latin {
        return Cow::Borrowed(text);
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        // A leading minus sign, not the hyphen inside "COVID-19".
        let negative = c == '-'
            && i + 1 < chars.len()
            && chars[i + 1].is_ascii_digit()
            && (i == 0 || !chars[i - 1].is_alphanumeric());
        let start = if negative { i + 1 } else { i };
        if !chars[start].is_ascii_digit() || !is_token_start(&chars, start) {
            out.push(c);
            i += 1;
            continue;
        }
        if let Some((words, next)) = parse_token(&chars, start) {
            if negative {
                out.push_str("minus ");
            }
            out.push_str(&words);
            i = next;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// A digit only starts a token when it is not glued to a word ("H2O").
fn is_token_start(chars: &[char], i: usize) -> bool {
    match i.checked_sub(1).map(|j| chars[j]) {
        None => true,
        Some(prev) => !prev.is_alphanumeric(),
    }
}

/// Parse one number (and an optional range) at `start`; returns its spoken
/// form and the index just past it.
fn parse_token(chars: &[char], start: usize) -> Option<(String, usize)> {
    let (int, mut i) = read_digits(chars, start)?;
    let mut frac: Option<Vec<u32>> = None;
    if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
        let (digits, next) = read_digit_list(chars, i + 1)?;
        frac = Some(digits);
        i = next;
    }
    let mut exponent: Option<i64> = None;
    if i < chars.len() && chars[i] == '^' {
        let mut j = i + 1;
        let mut negative = false;
        if j < chars.len() && (chars[j] == '-' || chars[j] == '−') {
            negative = true;
            j += 1;
        }
        if let Some((digits, next)) = read_digit_list(chars, j) {
            let value = digits.iter().fold(0i64, |acc, d| acc * 10 + i64::from(*d));
            exponent = Some(if negative { -value } else { value });
            i = next;
        }
    }

    let mut words = if let Some(exp) = exponent {
        format!("{} to the power of {}", cardinal(int), signed(exp))
    } else if let Some(digits) = &frac {
        let mut spoken = cardinal(int);
        spoken.push_str(" point");
        for digit in digits {
            spoken.push(' ');
            spoken.push_str(ONES[*digit as usize]);
        }
        spoken
    } else if let Some(rest) = ordinal_suffix(chars, i) {
        i = rest;
        ordinal(int)
    } else if let Some(rest) = decade_suffix(chars, i, int) {
        i = rest;
        decade(int)
    } else if is_year(int) {
        year(int)
    } else {
        cardinal(int)
    };

    // "50%" reads as "fifty percent"; the model handles the sign poorly.
    if i < chars.len() && chars[i] == '%' {
        words.push_str(" percent");
        i += 1;
    }

    // A dash between numbers is a range: "3–7 days", "1875–78".
    if i < chars.len()
        && matches!(chars[i], '-' | '–' | '—')
        && i + 1 < chars.len()
        && chars[i + 1].is_ascii_digit()
        && is_token_start(chars, i + 1)
    {
        if let Some((right, next)) = read_digits(chars, i + 1) {
            let right_words = range_right(int, right);
            words.push_str(" to ");
            words.push_str(&right_words);
            i = next;
        }
    }
    Some((words, i))
}

/// The right side of a year range is usually a shortened year: "1875–78".
fn range_right(left: u64, right: u64) -> String {
    // "1875–78" is spoken as "eighteen seventy-five to seventy-eight": the
    // right side keeps the left side's century.
    if is_year(left) && right < 100 {
        return two_digit(right as u32);
    }
    cardinal(right)
}

fn signed(value: i64) -> String {
    if value < 0 {
        format!("minus {}", cardinal(value.unsigned_abs()))
    } else {
        cardinal(value as u64)
    }
}

/// Digits with optional thousands separators, e.g. `650,000`.
fn read_digits(chars: &[char], start: usize) -> Option<(u64, usize)> {
    let (digits, end) = read_digit_list(chars, start)?;
    let mut value = 0u64;
    for digit in &digits {
        value = value.saturating_mul(10).saturating_add(u64::from(*digit));
    }
    Some((value, end))
}

fn read_digit_list(chars: &[char], start: usize) -> Option<(Vec<u32>, usize)> {
    let mut digits = Vec::new();
    let mut i = start;
    while i < chars.len() {
        if let Some(d) = chars[i].to_digit(10) {
            digits.push(d);
            i += 1;
        } else if chars[i] == ','
            && i + 1 < chars.len()
            && chars[i + 1].is_ascii_digit()
            && !digits.is_empty()
        {
            i += 1;
        } else {
            break;
        }
    }
    if digits.is_empty() {
        None
    } else {
        Some((digits, i))
    }
}

fn ordinal_suffix(chars: &[char], i: usize) -> Option<usize> {
    let rest: String = chars.get(i..i + 2)?.iter().collect();
    if rest.eq_ignore_ascii_case("st")
        || rest.eq_ignore_ascii_case("nd")
        || rest.eq_ignore_ascii_case("rd")
        || rest.eq_ignore_ascii_case("th")
    {
        let after = chars.get(i + 2).copied();
        if after.is_none_or(|c| !c.is_alphanumeric()) {
            return Some(i + 2);
        }
    }
    None
}

fn decade_suffix(chars: &[char], i: usize, value: u64) -> Option<usize> {
    if chars.get(i).is_some_and(|c| *c == 's')
        && chars.get(i + 1).is_none_or(|c| !c.is_alphanumeric())
        && (1000..=2099).contains(&value)
    {
        return Some(i + 1);
    }
    None
}

fn is_year(value: u64) -> bool {
    (1000..=2099).contains(&value)
}

fn year(value: u64) -> String {
    let value = value as u32;
    if value == 2000 {
        return "two thousand".to_string();
    }
    if (2001..=2009).contains(&value) {
        return format!("two thousand {}", cardinal(u64::from(value - 2000)));
    }
    if (2010..=2099).contains(&value) {
        return format!("twenty {}", two_digit(value % 100));
    }
    if value == 1000 {
        return "one thousand".to_string();
    }
    if (1001..=1099).contains(&value) {
        return format!("ten {}", two_digit(value % 100));
    }
    let high = two_digit(value / 100);
    let low = value % 100;
    if low == 0 {
        format!("{high} hundred")
    } else if low < 10 {
        format!("{high} oh {}", ONES[low as usize])
    } else {
        format!("{high} {}", two_digit(low))
    }
}

fn decade(value: u64) -> String {
    let words = year(value);
    let (head, last) = match words.rsplit_once(' ') {
        Some((head, last)) => (Some(head), last),
        None => (None, words.as_str()),
    };
    let plural = match last {
        "ten" => "tens",
        "hundred" => "hundreds",
        "thousand" => "thousands",
        other if other.ends_with('y') => {
            return format!(
                "{}{}ies",
                head.map(|h| format!("{h} ")).unwrap_or_default(),
                &other[..other.len() - 1]
            );
        }
        other => {
            return format!(
                "{}{}s",
                head.map(|h| format!("{h} ")).unwrap_or_default(),
                other
            )
        }
    };
    format!(
        "{}{plural}",
        head.map(|h| format!("{h} ")).unwrap_or_default()
    )
}

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];

const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn two_digit(value: u32) -> String {
    if value < 20 {
        ONES[value as usize].to_string()
    } else {
        let tens = TENS[(value / 10) as usize];
        let ones = value % 10;
        if ones == 0 {
            tens.to_string()
        } else {
            format!("{tens} {}", ONES[ones as usize])
        }
    }
}

fn cardinal(value: u64) -> String {
    if value < 20 {
        return ONES[value as usize].to_string();
    }
    if value < 100 {
        return two_digit(value as u32);
    }
    if value < 1_000 {
        let rest = value % 100;
        let words = format!("{} hundred", ONES[(value / 100) as usize]);
        return if rest == 0 {
            words
        } else {
            format!("{words} {}", two_digit(rest as u32))
        };
    }
    const SCALES: [(&str, u64); 6] = [
        ("quintillion", 1_000_000_000_000_000_000),
        ("quadrillion", 1_000_000_000_000_000),
        ("trillion", 1_000_000_000_000),
        ("billion", 1_000_000_000),
        ("million", 1_000_000),
        ("thousand", 1_000),
    ];
    for (name, scale) in SCALES {
        if value >= scale {
            let head = cardinal(value / scale);
            let rest = value % scale;
            return if rest == 0 {
                format!("{head} {name}")
            } else {
                format!("{head} {name} {}", cardinal(rest))
            };
        }
    }
    unreachable!("value below 1000 handled above")
}

fn ordinal(value: u64) -> String {
    let words = cardinal(value);
    let (head, last) = match words.rsplit_once(' ') {
        Some((head, last)) => (Some(head), last),
        None => (None, words.as_str()),
    };
    let last = match last {
        "one" => "first",
        "two" => "second",
        "three" => "third",
        "five" => "fifth",
        "eight" => "eighth",
        "nine" => "ninth",
        "twelve" => "twelfth",
        other if other.ends_with('y') => {
            return format!(
                "{}{}ieth",
                head.map(|h| format!("{h} ")).unwrap_or_default(),
                &other[..other.len() - 1]
            );
        }
        other => {
            return format!(
                "{}{other}th",
                head.map(|h| format!("{h} ")).unwrap_or_default()
            )
        }
    };
    format!(
        "{}{last}",
        head.map(|h| format!("{h} ")).unwrap_or_default()
    )
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x3040..=0x30FF
        | 0xAC00..=0xD7AF)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(text: &str) -> String {
        expand_english_numbers(text).into_owned()
    }

    #[test]
    fn thousands_are_spelled_out() {
        assert_eq!(
            expand("Even a long human life adds up to only about 650,000 hours."),
            "Even a long human life adds up to only about six hundred fifty thousand hours."
        );
    }

    #[test]
    fn years_read_as_years() {
        assert_eq!(
            expand("In 1960 he was born."),
            "In nineteen sixty he was born."
        );
        assert_eq!(expand("The year 2001."), "The year two thousand one.");
        assert_eq!(expand("By 2010 it was over."), "By twenty ten it was over.");
        assert_eq!(expand("Around 1066."), "Around ten sixty six.");
    }

    #[test]
    fn decades_ranges_and_decimals() {
        assert_eq!(expand("The 1950s."), "The nineteen fifties.");
        assert_eq!(
            expand("In 1875–78, Gibbs wrote."),
            "In eighteen seventy five to seventy eight, Gibbs wrote."
        );
        assert_eq!(expand("In just 3–7 days."), "In just three to seven days.");
        assert_eq!(
            expand("It is 2.5 metres long."),
            "It is two point five metres long."
        );
        assert_eq!(expand("A 24-hour day."), "A twenty four-hour day.");
    }

    #[test]
    fn powers_and_percent() {
        assert_eq!(
            expand("Thus 10^-43 is tiny."),
            "Thus ten to the power of minus forty three is tiny."
        );
        assert_eq!(expand("About 50% of them."), "About fifty percent of them.");
    }

    #[test]
    fn ordinals() {
        assert_eq!(expand("The 1st and 22nd."), "The first and twenty second.");
    }

    #[test]
    fn chinese_text_is_left_alone() {
        let text = "这是 650,000 小时。";
        assert_eq!(expand(text), text);
    }

    #[test]
    fn digits_inside_words_are_left_alone() {
        assert_eq!(expand("H2O and COVID-19."), "H2O and COVID-nineteen.");
    }
}
