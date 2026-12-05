//! Ad-hoc pronunciation overrides for one synthesis request.
//!
//! Engines disagree on how they read polyphonic characters and rare
//! characters, and the same text may need a different reading for a different
//! engine, voice or take. A global dictionary cannot express that, so a caller
//! attaches a small replacement list to the request instead: each `from` is
//! replaced by `to` only in the text handed to the engine, while the original
//! text stays in history and the UI.
//!
//! Two forms are accepted:
//!
//! * a plain replacement — `都城 => 督城` (homophone) or
//!   `祆教 => 拜火教` (synonym);
//! * pinyin, either as the right-hand side of a replacement
//!   (`都城 => dū chéng` / `都城 => du1 cheng2`) or inline in the text
//!   (`都{dū}城`). Pinyin is converted to a character with exactly that
//!   reading, because no supported engine accepts pronunciation markup.
//!
//! Inline annotations apply to the N Chinese characters immediately before
//! the braces, where N is the number of pinyin syllables.

use serde::{Deserialize, Serialize};

/// One `from => to` entry. `to` is either replacement text or toned pinyin;
/// see the module docs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    pub from: String,
    pub to: String,
}

/// A pronunciation override could not be applied. The message is shown to
/// the user as a bad request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PronounceError(pub String);

impl std::fmt::Display for PronounceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PronounceError {}

/// Upper bounds for stored overrides, so a stray paste cannot bloat a book
/// file or an engine command line.
pub const MAX_REPLACEMENTS: usize = 64;
const MAX_FROM_CHARS: usize = 64;
const MAX_TO_CHARS: usize = 256;

/// Parse one `原文 => 替换` line. A line without the separator is ignored.
///
/// A line whose first non-space character is `#` is a comment. Comments only
/// work at the start of a line, so `#` inside a replacement is kept.
pub fn parse_entry(raw: &str) -> Option<Replacement> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    let (from, to) = raw.split_once("=>")?;
    let from = from.trim();
    if from.is_empty() {
        return None;
    }
    Some(Replacement {
        from: from.to_string(),
        to: to.trim().to_string(),
    })
}

/// Parse a whole replacement table: one `原文 => 替换` per line, blank lines
/// and `#` comments skipped. This is what the settings page's global table
/// stores, so comments survive a save.
pub fn parse_entries(raw: &str) -> Vec<Replacement> {
    let mut list: Vec<Replacement> = raw.lines().filter_map(parse_entry).collect();
    sanitize(&mut list);
    list
}

/// Combine a global table with a request/segment table. The local table wins
/// when both define the same `from`, so a per-synthesis entry can correct a
/// global one. With `use_global` false only the local table is returned.
pub fn combine(
    global: &[Replacement],
    local: &[Replacement],
    use_global: bool,
) -> Vec<Replacement> {
    if !use_global {
        return local.to_vec();
    }
    let mut out = global.to_vec();
    for entry in local {
        match out.iter().position(|existing| existing.from == entry.from) {
            Some(index) => out[index] = entry.clone(),
            None => out.push(entry.clone()),
        }
    }
    out
}

/// Trim, drop empty entries and cap the list. Call before storing or applying
/// so the engine never sees whitespace-only or oversized entries.
pub fn sanitize(list: &mut Vec<Replacement>) {
    list.retain(|entry| !entry.from.trim().is_empty());
    for entry in list.iter_mut() {
        entry.from = entry.from.trim().chars().take(MAX_FROM_CHARS).collect();
        entry.to = entry.to.trim().chars().take(MAX_TO_CHARS).collect();
    }
    list.truncate(MAX_REPLACEMENTS);
}

/// Apply the replacement list and any inline pinyin annotations. The result
/// is what the engine speaks; [`strip_annotations`] is the display form.
pub fn apply(text: &str, replacements: &[Replacement]) -> Result<String, PronounceError> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for entry in replacements {
        let from = entry.from.trim();
        if from.is_empty() {
            continue;
        }
        // Skip entries that cannot match. Besides being faster, this keeps a
        // malformed pinyin entry in the global table from breaking every
        // synthesis: it only errors when its `from` actually occurs.
        if !text.contains(from) {
            continue;
        }
        // A right-hand side that reads as toned pinyin is a pronunciation
        // hint over `from`; anything else is literal replacement text.
        let to = match pinyin_value(&entry.to) {
            Some(syllables) => convert_pinyin(from, &syllables)?,
            None => entry.to.clone(),
        };
        entries.push((from.to_string(), to));
    }
    // Longest first; a stable sort keeps the caller's order for equal
    // lengths. A longer `from` is always the more specific match.
    entries.sort_by_key(|(from, _)| std::cmp::Reverse(from.chars().count()));
    let replaced = replace_all(text, &entries);
    apply_inline(&replaced)
}

/// The original text without inline pinyin annotations. Used for history and
/// any display surface, so the reader never sees `都{dū}`.
pub fn strip_annotations(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            if let Some(close) = find_close(&chars, i) {
                let content: String = chars[i + 1..close].iter().collect();
                if let Some(syllables) = parse_pinyin(&content) {
                    if has_source(&chars, i, syllables.len()) {
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn find_close(chars: &[char], open: usize) -> Option<usize> {
    (open + 1..chars.len()).find(|&j| chars[j] == '}')
}

/// Whether the `count` characters immediately before `open` are all Han.
fn has_source(chars: &[char], open: usize, count: usize) -> bool {
    open >= count && chars[open - count..open].iter().all(|&c| is_han(c))
}

fn apply_inline(text: &str) -> Result<String, PronounceError> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            if let Some(close) = find_close(&chars, i) {
                let content: String = chars[i + 1..close].iter().collect();
                if let Some(syllables) = parse_pinyin(&content) {
                    if has_source(&chars, i, syllables.len()) {
                        let start = out.len() - syllables.len();
                        let source: String = out[start..].iter().collect();
                        let converted = convert_pinyin(&source, &syllables)?;
                        out.truncate(start);
                        out.extend(converted.chars());
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    Ok(out.into_iter().collect())
}

fn replace_all(text: &str, entries: &[(String, String)]) -> String {
    if entries.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'outer: while !rest.is_empty() {
        for (from, to) in entries {
            if let Some(after) = rest.strip_prefix(from.as_str()) {
                out.push_str(to);
                rest = after;
                continue 'outer;
            }
        }
        let ch = rest.chars().next().expect("rest is non-empty");
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Convert `source` (one Chinese character per syllable) to unambiguous
/// homophones. A syllable with no built-in homophone keeps its character,
/// which is right when it was already correct and lets the user fall back to
/// writing the character directly.
fn convert_pinyin(source: &str, syllables: &[String]) -> Result<String, PronounceError> {
    let chars: Vec<char> = source.chars().collect();
    if chars.len() != syllables.len() {
        return Err(PronounceError(format!(
            "pinyin has {} syllables but \"{source}\" has {} characters",
            syllables.len(),
            chars.len()
        )));
    }
    let mut out = String::with_capacity(source.len());
    for (ch, syllable) in chars.iter().zip(syllables) {
        if !is_han(*ch) {
            return Err(PronounceError(format!(
                "pinyin overrides can only replace Chinese characters, not '{ch}'"
            )));
        }
        match homophone(syllable) {
            Some(homophone) => out.push_str(homophone),
            None => out.push(*ch),
        }
    }
    Ok(out)
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn homophone(syllable: &str) -> Option<&'static str> {
    SYLLABLE_HOMOPHONES
        .binary_search_by(|(key, _)| key.cmp(&syllable))
        .ok()
        .map(|index| SYLLABLE_HOMOPHONES[index].1)
}

/// Parse a replacement right-hand side as pinyin. A tone mark or a tone
/// digit is required (or an explicit `{...}` wrapper), so English text such
/// as `Xian Jiao` is not mistaken for a pronunciation.
fn pinyin_value(raw: &str) -> Option<Vec<String>> {
    let raw = raw.trim();
    let (inner, explicit) = match raw.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        Some(inner) => (inner.trim(), true),
        None => (raw, false),
    };
    let has_tone = inner
        .chars()
        .any(|c| toned(c).is_some() || c.is_ascii_digit());
    if !explicit && !has_tone {
        return None;
    }
    parse_pinyin(inner)
}

/// Parse a whitespace/apostrophe/hyphen separated pinyin sequence into
/// tone-number syllables (`dū` -> `du1`).
pub fn parse_pinyin(raw: &str) -> Option<Vec<String>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for token in raw.split(|c: char| c.is_whitespace() || c == '\'' || c == '-') {
        if token.is_empty() {
            continue;
        }
        out.push(normalize_syllable(token)?);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn normalize_syllable(token: &str) -> Option<String> {
    let chars: Vec<char> = token.chars().collect();
    let mut base = String::new();
    let mut tone: Option<char> = None;
    for (index, &c) in chars.iter().enumerate() {
        if let Some((vowel, digit)) = toned(c) {
            if tone.is_some() {
                return None;
            }
            base.push(vowel);
            tone = Some(digit);
        } else if c.is_ascii_digit() {
            // A tone digit only belongs at the end: `dou1`, not `do1u`.
            if tone.is_some() || index + 1 != chars.len() || !('1'..='5').contains(&c) {
                return None;
            }
            tone = Some(c);
        } else if c == 'ü' || c == 'Ü' {
            base.push('ü');
        } else {
            let lower = c.to_ascii_lowercase();
            if !lower.is_ascii_lowercase() {
                return None;
            }
            base.push(if lower == 'v' { 'ü' } else { lower });
        }
    }
    if base.is_empty() {
        return None;
    }
    Some(format!("{base}{}", tone.unwrap_or('5')))
}

/// A tone-marked vowel and its base vowel + tone digit.
fn toned(c: char) -> Option<(char, char)> {
    Some(match c {
        'ā' => ('a', '1'),
        'á' => ('a', '2'),
        'ǎ' => ('a', '3'),
        'à' => ('a', '4'),
        'ē' => ('e', '1'),
        'é' => ('e', '2'),
        'ě' => ('e', '3'),
        'è' => ('e', '4'),
        'ī' => ('i', '1'),
        'í' => ('i', '2'),
        'ǐ' => ('i', '3'),
        'ì' => ('i', '4'),
        'ō' => ('o', '1'),
        'ó' => ('o', '2'),
        'ǒ' => ('o', '3'),
        'ò' => ('o', '4'),
        'ū' => ('u', '1'),
        'ú' => ('u', '2'),
        'ǔ' => ('u', '3'),
        'ù' => ('u', '4'),
        'ǖ' => ('ü', '1'),
        'ǘ' => ('ü', '2'),
        'ǚ' => ('ü', '3'),
        'ǜ' => ('ü', '4'),
        _ => return None,
    })
}

/// Toned pinyin (tone-number form) -> a character whose only reading is that
/// syllable, so the engine cannot choose a different one. Generated from
/// pinyin-data + jieba frequencies: single-reading characters in the 4,000
/// most common, with a frequency of at least 1,000, highest first. Syllables
/// without such a character are absent and keep the original character.
///
/// `e1 -> 婀` is the one manual exception: pinyin-data also lists a rare ě
/// reading, but 婀 is the only practical character that forces the ē reading
/// (needed for 阿 in words like 阿谀 / 阿房宫).
static SYLLABLE_HOMOPHONES: &[(&str, &str)] = &[
    ("ai1", "哀"),
    ("ai3", "矮"),
    ("ai4", "爱"),
    ("an1", "安"),
    ("an4", "案"),
    ("ao2", "鳌"),
    ("ba1", "巴"),
    ("ba4", "爸"),
    ("bai3", "摆"),
    ("bai4", "败"),
    ("ban1", "班"),
    ("ban3", "板"),
    ("ban4", "办"),
    ("bang1", "邦"),
    ("bang3", "绑"),
    ("bang4", "棒"),
    ("bao1", "孢"),
    ("bao3", "保"),
    ("bao4", "报"),
    ("bei1", "杯"),
    ("bei4", "备"),
    ("ben1", "锛"),
    ("ben3", "苯"),
    ("ben4", "笨"),
    ("beng1", "崩"),
    ("bi1", "逼"),
    ("bi2", "鼻"),
    ("bi3", "笔"),
    ("bi4", "必"),
    ("bian1", "编"),
    ("bian3", "匾"),
    ("bian4", "变"),
    ("biao1", "标"),
    ("biao3", "表"),
    ("bie1", "憋"),
    ("bin1", "宾"),
    ("bing1", "兵"),
    ("bing3", "秉"),
    ("bing4", "病"),
    ("bo1", "拨"),
    ("bo2", "博"),
    ("bu3", "补"),
    ("bu4", "布"),
    ("ca1", "擦"),
    ("cai1", "猜"),
    ("cai2", "财"),
    ("cai3", "彩"),
    ("cai4", "菜"),
    ("can2", "残"),
    ("can3", "惨"),
    ("can4", "灿"),
    ("cang1", "仓"),
    ("cao1", "操"),
    ("cao2", "曹"),
    ("ce4", "策"),
    ("ceng2", "层"),
    ("cha2", "茶"),
    ("cha4", "诧"),
    ("chan2", "缠"),
    ("chan3", "产"),
    ("chang2", "常"),
    ("chang4", "唱"),
    ("chao1", "钞"),
    ("chao2", "潮"),
    ("chao3", "炒"),
    ("che3", "扯"),
    ("che4", "撤"),
    ("chen1", "琛"),
    ("chen2", "陈"),
    ("chen4", "衬"),
    ("cheng1", "撑"),
    ("cheng2", "成"),
    ("chi1", "痴"),
    ("chi2", "持"),
    ("chi3", "齿"),
    ("chi4", "赤"),
    ("chong1", "充"),
    ("chong2", "崇"),
    ("chong3", "宠"),
    ("chou1", "抽"),
    ("chou2", "筹"),
    ("chou3", "丑"),
    ("chu1", "出"),
    ("chu2", "厨"),
    ("chu3", "楚"),
    ("chu4", "触"),
    ("chuan1", "川"),
    ("chuan2", "船"),
    ("chuan3", "喘"),
    ("chuang2", "床"),
    ("chuang3", "闯"),
    ("chui2", "锤"),
    ("chun2", "纯"),
    ("chun3", "蠢"),
    ("chuo1", "戳"),
    ("ci2", "词"),
    ("ci3", "此"),
    ("ci4", "赐"),
    ("cong1", "聪"),
    ("cong2", "丛"),
    ("cou4", "凑"),
    ("cu1", "粗"),
    ("cuan4", "窜"),
    ("cui1", "催"),
    ("cui4", "翠"),
    ("cun1", "村"),
    ("cun2", "存"),
    ("cuo1", "磋"),
    ("cuo4", "错"),
    ("da2", "鞑"),
    ("dai4", "代"),
    ("dan1", "丹"),
    ("dan4", "蛋"),
    ("dang3", "党"),
    ("dang4", "荡"),
    ("dao3", "导"),
    ("dao4", "到"),
    ("de2", "德"),
    ("deng3", "等"),
    ("deng4", "瞪"),
    ("di1", "低"),
    ("di2", "迪"),
    ("di4", "第"),
    ("dian1", "颠"),
    ("dian3", "点"),
    ("dian4", "电"),
    ("diao1", "雕"),
    ("diao4", "吊"),
    ("die1", "爹"),
    ("die2", "叠"),
    ("ding1", "叮"),
    ("ding3", "顶"),
    ("ding4", "定"),
    ("diu1", "丢"),
    ("dong1", "东"),
    ("dong3", "懂"),
    ("dong4", "动"),
    ("dou1", "兜"),
    ("dou3", "抖"),
    ("dou4", "豆"),
    ("du1", "督"),
    ("du2", "独"),
    ("du3", "赌"),
    ("du4", "渡"),
    ("duan1", "端"),
    ("duan3", "短"),
    ("duan4", "段"),
    ("dui4", "对"),
    ("dun1", "墩"),
    ("duo1", "多"),
    ("duo2", "夺"),
    ("duo3", "躲"),
    ("duo4", "舵"),
    // 婀 is normally ē (婀娜); pinyin-data also lists a rare ě, but it is
    // the only practical character that can force ē for 阿 (ā/ē).
    ("e1", "婀"),
    ("e2", "额"),
    ("e4", "鄂"),
    ("en1", "恩"),
    ("er3", "尔"),
    ("er4", "二"),
    ("fa2", "罚"),
    ("fa3", "法"),
    ("fan1", "翻"),
    ("fan2", "凡"),
    ("fan3", "返"),
    ("fan4", "范"),
    ("fang1", "芳"),
    ("fang2", "防"),
    ("fang3", "访"),
    ("fei1", "飞"),
    ("fei3", "斐"),
    ("fei4", "费"),
    ("fen1", "纷"),
    ("fen2", "坟"),
    ("fen3", "粉"),
    ("fen4", "愤"),
    ("feng1", "风"),
    ("feng2", "綘"),
    ("feng4", "奉"),
    ("fu1", "肤"),
    ("fu2", "符"),
    ("fu3", "府"),
    ("fu4", "复"),
    ("ga4", "尬"),
    ("gai1", "该"),
    ("gai3", "改"),
    ("gai4", "丐"),
    ("gan1", "肝"),
    ("gan3", "敢"),
    ("gan4", "赣"),
    ("gang1", "刚"),
    ("gao1", "糕"),
    ("gao3", "稿"),
    ("gao4", "诰"),
    ("ge1", "哥"),
    ("ge2", "阁"),
    ("gen1", "根"),
    ("geng1", "耕"),
    ("geng3", "梗"),
    ("gong1", "工"),
    ("gong3", "巩"),
    ("gong4", "贡"),
    ("gou1", "沟"),
    ("gou3", "狗"),
    ("gou4", "构"),
    ("gu1", "姑"),
    ("gu3", "股"),
    ("gu4", "故"),
    ("gua1", "瓜"),
    ("gua3", "寡"),
    ("gua4", "挂"),
    ("guai1", "乖"),
    ("guai3", "拐"),
    ("guai4", "怪"),
    ("guan1", "关"),
    ("guan3", "管"),
    ("guan4", "贯"),
    ("gui1", "规"),
    ("gui3", "鬼"),
    ("gui4", "贵"),
    ("gun3", "滚"),
    ("guo1", "锅"),
    ("guo2", "国"),
    ("guo3", "裹"),
    ("hai2", "孩"),
    ("hai3", "海"),
    ("hai4", "骇"),
    ("han2", "韩"),
    ("han4", "汉"),
    ("hang2", "航"),
    ("hao2", "毫"),
    ("hao4", "灏"),
    ("he2", "河"),
    ("he4", "贺"),
    ("hei1", "黑"),
    ("hen3", "很"),
    ("hen4", "恨"),
    ("heng2", "衡"),
    ("hong1", "轰"),
    ("hong2", "洪"),
    ("hou2", "猴"),
    ("hou3", "吼"),
    ("hou4", "后"),
    ("hu1", "乎"),
    ("hu2", "湖"),
    ("hu4", "护"),
    ("hua1", "花"),
    ("hua4", "话"),
    ("huai2", "淮"),
    ("huan1", "欢"),
    ("huan2", "环"),
    ("huan3", "缓"),
    ("huan4", "换"),
    ("huang2", "黄"),
    ("huang3", "谎"),
    ("hui1", "挥"),
    ("hui2", "回"),
    ("hui3", "悔"),
    ("hui4", "汇"),
    ("hun1", "婚"),
    ("hun2", "魂"),
    ("huo2", "佸"),
    ("huo3", "鈥"),
    ("huo4", "获"),
    ("ji1", "基"),
    ("ji2", "级"),
    ("ji3", "挤"),
    ("ji4", "计"),
    ("jia1", "加"),
    ("jia2", "颊"),
    ("jia3", "甲"),
    ("jia4", "架"),
    ("jian1", "坚"),
    ("jian3", "检"),
    ("jian4", "建"),
    ("jiang1", "江"),
    ("jiang3", "讲"),
    ("jiang4", "匠"),
    ("jiao1", "交"),
    ("jiao3", "搅"),
    ("jiao4", "叫"),
    ("jie1", "阶"),
    ("jie2", "截"),
    ("jie4", "界"),
    ("jin1", "今"),
    ("jin3", "紧"),
    ("jin4", "进"),
    ("jing1", "京"),
    ("jing3", "警"),
    ("jing4", "境"),
    ("jiu1", "纠"),
    ("jiu3", "酒"),
    ("jiu4", "就"),
    ("ju1", "驹"),
    ("ju2", "局"),
    ("ju3", "举"),
    ("ju4", "具"),
    ("juan1", "鹃"),
    ("juan4", "眷"),
    ("jue2", "决"),
    ("jun1", "军"),
    ("jun4", "郡"),
    ("kai1", "开"),
    ("kai3", "凯"),
    ("kan1", "刊"),
    ("kan3", "砍"),
    ("kang1", "慷"),
    ("kao3", "考"),
    ("kao4", "靠"),
    ("ke1", "颗"),
    ("ke4", "克"),
    ("ken3", "肯"),
    ("kong3", "孔"),
    ("kou3", "口"),
    ("kou4", "扣"),
    ("ku1", "哭"),
    ("ku4", "库"),
    ("kua3", "垮"),
    ("kuai4", "快"),
    ("kuan1", "宽"),
    ("kuang4", "况"),
    ("kui1", "盔"),
    ("kui4", "愧"),
    ("kun1", "坤"),
    ("kun4", "困"),
    ("kuo4", "扩"),
    ("la4", "辣"),
    ("lai2", "来"),
    ("lai4", "赖"),
    ("lan2", "兰"),
    ("lan3", "览"),
    ("lan4", "烂"),
    ("lang2", "廊"),
    ("lang3", "朗"),
    ("lao1", "捞"),
    ("lao2", "劳"),
    ("lao3", "老"),
    ("lei3", "垒"),
    ("lei4", "类"),
    ("leng4", "愣"),
    ("li2", "黎"),
    ("li3", "理"),
    ("li4", "力"),
    ("lian2", "联"),
    ("lian3", "脸"),
    ("lian4", "练"),
    ("liang2", "粮"),
    ("liang3", "两"),
    ("liang4", "辆"),
    ("liao2", "疗"),
    ("lie4", "烈"),
    ("lin2", "林"),
    ("lin3", "凛"),
    ("ling2", "陵"),
    ("ling3", "领"),
    ("ling4", "另"),
    ("liu2", "流"),
    ("liu3", "柳"),
    ("long2", "龙"),
    ("long3", "垄"),
    ("lou2", "楼"),
    ("lou4", "陋"),
    ("lu2", "卢"),
    ("lu3", "鲁"),
    ("lu4", "录"),
    ("luan4", "乱"),
    ("lun2", "轮"),
    ("luo2", "逻"),
    ("luo3", "裸"),
    ("luo4", "洛"),
    ("lü2", "驴"),
    ("lü3", "旅"),
    ("lü4", "律"),
    ("lüe4", "略"),
    ("ma1", "妈"),
    ("ma3", "马"),
    ("ma4", "骂"),
    ("mai3", "买"),
    ("mai4", "卖"),
    ("man2", "蛮"),
    ("man3", "满"),
    ("man4", "曼"),
    ("mang2", "忙"),
    ("mao2", "矛"),
    ("mao4", "贸"),
    ("mei2", "梅"),
    ("mei3", "美"),
    ("mei4", "妹"),
    ("men2", "门"),
    ("men4", "焖"),
    ("meng3", "猛"),
    ("meng4", "梦"),
    ("mi2", "弥"),
    ("mi3", "米"),
    ("mi4", "密"),
    ("mian2", "棉"),
    ("mian3", "沔"),
    ("mian4", "面"),
    ("miao2", "苗"),
    ("miao3", "秒"),
    ("miao4", "庙"),
    ("mie4", "灭"),
    ("min2", "民"),
    ("min3", "敏"),
    ("ming2", "鸣"),
    ("ming4", "命"),
    ("miu4", "谬"),
    ("mo2", "魔"),
    ("mo4", "默"),
    ("mou2", "谋"),
    ("mu3", "亩"),
    ("mu4", "目"),
    ("na2", "拿"),
    ("na4", "纳"),
    ("nai3", "奶"),
    ("nai4", "奈"),
    ("nan2", "男"),
    ("nao2", "挠"),
    ("nao3", "脑"),
    ("nao4", "闹"),
    ("nen4", "嫩"),
    ("ni3", "你"),
    ("ni4", "逆"),
    ("nian3", "碾"),
    ("nian4", "念"),
    ("niang2", "娘"),
    ("nie1", "捏"),
    ("nie4", "涅"),
    ("nin2", "您"),
    ("ning2", "凝"),
    ("niu2", "牛"),
    ("niu3", "纽"),
    ("nong2", "农"),
    ("nu2", "奴"),
    ("nu3", "努"),
    ("nu4", "怒"),
    ("nuo2", "挪"),
    ("nuo4", "诺"),
    ("ou1", "欧"),
    ("ou3", "偶"),
    ("pa1", "啪"),
    ("pa2", "爬"),
    ("pai2", "牌"),
    ("pan1", "攀"),
    ("pan2", "盘"),
    ("pan4", "判"),
    ("pang2", "庞"),
    ("pao1", "抛"),
    ("pei1", "胚"),
    ("pei2", "陪"),
    ("pei4", "配"),
    ("pen2", "盆"),
    ("peng1", "烹"),
    ("peng2", "朋"),
    ("peng4", "碰"),
    ("pi1", "披"),
    ("pi2", "皮"),
    ("pi3", "匹"),
    ("pi4", "屁"),
    ("pian1", "偏"),
    ("pian4", "骗"),
    ("piao1", "飘"),
    ("pin2", "频"),
    ("pin3", "品"),
    ("ping2", "评"),
    ("po1", "坡"),
    ("po2", "婆"),
    ("po4", "破"),
    ("pu3", "普"),
    ("qi1", "欺"),
    ("qi2", "旗"),
    ("qi3", "起"),
    ("qi4", "器"),
    ("qia4", "恰"),
    ("qian1", "千"),
    ("qian2", "钱"),
    ("qian3", "谴"),
    ("qian4", "欠"),
    ("qiang1", "枪"),
    ("qiang2", "墙"),
    ("qiao1", "敲"),
    ("qiao2", "桥"),
    ("qiao3", "巧"),
    ("qiao4", "窍"),
    ("qie4", "窃"),
    ("qin1", "钦"),
    ("qin2", "秦"),
    ("qin3", "笉"),
    ("qing1", "轻"),
    ("qing2", "情"),
    ("qing3", "请"),
    ("qing4", "庆"),
    ("qiong2", "穷"),
    ("qiu1", "秋"),
    ("qiu2", "求"),
    ("qu1", "趋"),
    ("qu2", "衢"),
    ("qu4", "闃"),
    ("quan2", "全"),
    ("quan3", "犬"),
    ("quan4", "劝"),
    ("que4", "却"),
    ("qun2", "群"),
    ("ran2", "然"),
    ("ran3", "染"),
    ("rang3", "壤"),
    ("rang4", "让"),
    ("rao2", "饶"),
    ("re4", "热"),
    ("ren2", "人"),
    ("ren4", "认"),
    ("reng2", "仍"),
    ("ri4", "日"),
    ("rong2", "荣"),
    ("rou2", "柔"),
    ("ru2", "如"),
    ("ru3", "乳"),
    ("ru4", "入"),
    ("ruan3", "软"),
    ("rui4", "瑞"),
    ("run4", "润"),
    ("ruo4", "弱"),
    ("sa4", "萨"),
    ("sai4", "赛"),
    ("san1", "三"),
    ("san3", "伞"),
    ("sang1", "桑"),
    ("sang3", "嗓"),
    ("sao1", "骚"),
    ("sao3", "嫂"),
    ("se4", "瑟"),
    ("sen1", "森"),
    ("sha1", "杀"),
    ("sha3", "傻"),
    ("sha4", "霎"),
    ("shai1", "筛"),
    ("shai4", "晒"),
    ("shan1", "山"),
    ("shan3", "闪"),
    ("shan4", "善"),
    ("shang1", "商"),
    ("shang3", "赏"),
    ("shao1", "烧"),
    ("shao4", "绍"),
    ("she1", "奢"),
    ("she4", "设"),
    ("shen1", "深"),
    ("shen3", "审"),
    ("shen4", "肾"),
    ("sheng1", "生"),
    ("sheng2", "绳"),
    ("sheng4", "剩"),
    ("shi1", "师"),
    ("shi2", "时"),
    ("shi3", "使"),
    ("shi4", "世"),
    ("shou1", "收"),
    ("shou3", "手"),
    ("shou4", "授"),
    ("shu1", "书"),
    ("shu3", "署"),
    ("shu4", "树"),
    ("shua3", "耍"),
    ("shuai1", "摔"),
    ("shuai3", "甩"),
    ("shuai4", "帅"),
    ("shuang1", "双"),
    ("shui3", "水"),
    ("shui4", "睡"),
    ("shun4", "顺"),
    ("shuo4", "硕"),
    ("si1", "私"),
    ("si3", "死"),
    ("si4", "四"),
    ("song1", "松"),
    ("song3", "耸"),
    ("song4", "送"),
    ("sou1", "艘"),
    ("su1", "苏"),
    ("su2", "俗"),
    ("su4", "速"),
    ("suan1", "酸"),
    ("suan4", "算"),
    ("sui1", "虽"),
    ("sui2", "随"),
    ("sui3", "髓"),
    ("sui4", "岁"),
    ("sun1", "孙"),
    ("sun3", "损"),
    ("suo3", "所"),
    ("ta4", "榻"),
    ("tai1", "胎"),
    ("tai4", "态"),
    ("tan1", "滩"),
    ("tan2", "谈"),
    ("tan3", "坦"),
    ("tan4", "碳"),
    ("tang2", "堂"),
    ("tang4", "烫"),
    ("tao1", "涛"),
    ("tao2", "逃"),
    ("tao3", "讨"),
    ("te4", "特"),
    ("teng2", "腾"),
    ("ti2", "题"),
    ("ti4", "替"),
    ("tian1", "天"),
    ("tian2", "田"),
    ("tiao2", "条"),
    ("tie1", "贴"),
    ("tie3", "铁"),
    ("ting1", "厅"),
    ("ting2", "停"),
    ("ting3", "艇"),
    ("tong2", "铜"),
    ("tong3", "统"),
    ("tong4", "痛"),
    ("tou1", "偷"),
    ("tu1", "突"),
    ("tu2", "图"),
    ("tuan2", "鏄"),
    ("tui1", "推"),
    ("tui3", "腿"),
    ("tui4", "退"),
    ("tuo1", "托"),
    ("tuo2", "驼"),
    ("tuo3", "妥"),
    ("wa1", "挖"),
    ("wai4", "外"),
    ("wan1", "湾"),
    ("wan2", "玩"),
    ("wan3", "晚"),
    ("wan4", "腕"),
    ("wang3", "网"),
    ("wang4", "望"),
    ("wei1", "微"),
    ("wei2", "维"),
    ("wei3", "伟"),
    ("wei4", "未"),
    ("wen2", "文"),
    ("wen3", "稳"),
    ("wen4", "问"),
    ("wo1", "窝"),
    ("wo3", "我"),
    ("wo4", "卧"),
    ("wu1", "屋"),
    ("wu2", "芜"),
    ("wu3", "武"),
    ("wu4", "物"),
    ("xi1", "西"),
    ("xi2", "席"),
    ("xi4", "细"),
    ("xia1", "瞎"),
    ("xia2", "辖"),
    ("xia4", "下"),
    ("xian1", "先"),
    ("xian2", "闲"),
    ("xian3", "显"),
    ("xian4", "现"),
    ("xiang1", "乡"),
    ("xiang2", "祥"),
    ("xiang3", "想"),
    ("xiang4", "向"),
    ("xiao1", "消"),
    ("xiao3", "小"),
    ("xiao4", "笑"),
    ("xie2", "协"),
    ("xie4", "谢"),
    ("xin1", "心"),
    ("xing1", "星"),
    ("xing2", "形"),
    ("xing4", "性"),
    ("xiong1", "胸"),
    ("xiong2", "雄"),
    ("xiu1", "修"),
    ("xiu3", "朽"),
    ("xiu4", "秀"),
    ("xu1", "须"),
    ("xu2", "徐"),
    ("xu4", "续"),
    ("xuan1", "宣"),
    ("xuan2", "悬"),
    ("xuan3", "选"),
    ("xue1", "薛"),
    ("xue2", "学"),
    ("xue3", "雪"),
    ("xun1", "勋"),
    ("xun2", "询"),
    ("xun4", "训"),
    ("ya1", "鸭"),
    ("ya2", "崖"),
    ("ya4", "亚"),
    ("yan1", "嫣"),
    ("yan2", "严"),
    ("yan4", "验"),
    ("yang2", "阳"),
    ("yang3", "养"),
    ("yao1", "腰"),
    ("yao2", "摇"),
    ("yao4", "药"),
    ("ye2", "爷"),
    ("ye3", "冶"),
    ("ye4", "业"),
    ("yi1", "伊"),
    ("yi2", "宜"),
    ("yi3", "蚁"),
    ("yi4", "义"),
    ("yin1", "因"),
    ("yin2", "银"),
    ("yin3", "引"),
    ("ying1", "鹰"),
    ("ying2", "营"),
    ("ying3", "影"),
    ("yong1", "拥"),
    ("yong3", "永"),
    ("yong4", "用"),
    ("you1", "幽"),
    ("you2", "尤"),
    ("you3", "友"),
    ("you4", "又"),
    ("yu1", "淤"),
    ("yu2", "鱼"),
    ("yu3", "宇"),
    ("yu4", "域"),
    ("yuan1", "冤"),
    ("yuan2", "原"),
    ("yuan3", "远"),
    ("yuan4", "院"),
    ("yue1", "曰"),
    ("yue4", "岳"),
    ("yun2", "云"),
    ("yun4", "孕"),
    ("za2", "砸"),
    ("zai1", "灾"),
    ("zai3", "宰"),
    ("zai4", "在"),
    ("zan4", "赞"),
    ("zang4", "葬"),
    ("zao1", "遭"),
    ("zao3", "早"),
    ("zao4", "灶"),
    ("ze2", "则"),
    ("zei2", "贼"),
    ("zen3", "怎"),
    ("zeng1", "熷"),
    ("zeng4", "赠"),
    ("zha1", "渣"),
    ("zha2", "闸"),
    ("zha3", "眨"),
    ("zha4", "诈"),
    ("zhai1", "斋"),
    ("zhai3", "窄"),
    ("zhai4", "债"),
    ("zhan1", "瞻"),
    ("zhan3", "展"),
    ("zhan4", "战"),
    ("zhang1", "张"),
    ("zhang3", "掌"),
    ("zhang4", "丈"),
    ("zhao1", "钊"),
    ("zhao3", "沼"),
    ("zhao4", "照"),
    ("zhe1", "遮"),
    ("zhe2", "哲"),
    ("zhe3", "者"),
    ("zhe4", "浙"),
    ("zhen1", "真"),
    ("zhen3", "诊"),
    ("zhen4", "镇"),
    ("zheng1", "争"),
    ("zheng3", "整"),
    ("zheng4", "证"),
    ("zhi1", "织"),
    ("zhi2", "直"),
    ("zhi3", "止"),
    ("zhi4", "制"),
    ("zhong1", "终"),
    ("zhong3", "肿"),
    ("zhong4", "仲"),
    ("zhou1", "州"),
    ("zhou3", "肘"),
    ("zhou4", "宙"),
    ("zhu1", "诸"),
    ("zhu2", "竹"),
    ("zhu3", "煮"),
    ("zhu4", "住"),
    ("zhua1", "抓"),
    ("zhuan1", "专"),
    ("zhuang1", "装"),
    ("zhuang4", "状"),
    ("zhui1", "锥"),
    ("zhui4", "坠"),
    ("zhun3", "准"),
    ("zhuo1", "桌"),
    ("zhuo2", "灼"),
    ("zi1", "资"),
    ("zi3", "紫"),
    ("zi4", "自"),
    ("zong1", "宗"),
    ("zong3", "总"),
    ("zong4", "纵"),
    ("zou1", "邹"),
    ("zou3", "走"),
    ("zu3", "组"),
    ("zui3", "嘴"),
    ("zui4", "罪"),
    ("zun1", "尊"),
    ("zuo2", "昨"),
    ("zuo3", "左"),
    ("zuo4", "做"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(from: &str, to: &str) -> Replacement {
        Replacement {
            from: from.into(),
            to: to.into(),
        }
    }

    #[test]
    fn parses_entries_and_ignores_noise() {
        let parsed = parse_entry("  都城 => 督城 ").unwrap();
        assert_eq!(parsed, entry("都城", "督城"));
        assert_eq!(parse_entry("=> 督城"), None);
        assert_eq!(parse_entry("都城"), None);
        assert_eq!(parse_entry("都 => ").unwrap().to, "");
    }

    #[test]
    fn comments_work_only_at_the_start_of_a_line() {
        assert_eq!(parse_entry("# 都城 => 督城"), None);
        assert_eq!(parse_entry("   # 都城 => 督城"), None);
        // A `#` inside the replacement is ordinary text.
        assert_eq!(parse_entry("编号 => #1"), Some(entry("编号", "#1")));
        let list = parse_entries(
            "# 调试用\n\
             都城 => 督城\n\
             \n\
             祆教 => 拜火教  # 行尾注释属于替换内容\n",
        );
        assert_eq!(
            list,
            vec![
                entry("都城", "督城"),
                entry("祆教", "拜火教  # 行尾注释属于替换内容"),
            ]
        );
    }

    #[test]
    fn combine_lets_the_local_table_win() {
        let global = vec![entry("都城", "督城"), entry("祆教", "拜火教")];
        let local = vec![entry("都城", "兜城"), entry("崇祯", "崇桢")];
        assert_eq!(
            combine(&global, &local, true),
            vec![
                entry("都城", "兜城"),
                entry("祆教", "拜火教"),
                entry("崇祯", "崇桢"),
            ]
        );
        assert_eq!(combine(&global, &local, false), local);
    }

    #[test]
    fn an_unused_bad_pinyin_entry_does_not_break_synthesis() {
        // The global table may contain an entry that only makes sense for
        // other text; a malformed one must not fail unrelated requests.
        let bad = entry("都城", "dū");
        assert_eq!(
            apply("我们都去", std::slice::from_ref(&bad)).unwrap(),
            "我们都去"
        );
        assert!(apply("都城", &[bad]).is_err());
    }

    #[test]
    fn replaces_only_the_given_occurrences() {
        let text = "都城很大，我们都去。";
        let out = apply(text, &[entry("都城", "督城")]).unwrap();
        assert_eq!(out, "督城很大，我们都去。");
    }

    #[test]
    fn prefers_the_longest_match() {
        let out = apply("崇祯的都城", &[entry("都", "兜"), entry("都城", "督城")]).unwrap();
        assert_eq!(out, "崇祯的督城");
    }

    #[test]
    fn does_not_rescan_replaced_text() {
        let out = apply("ab", &[entry("a", "b"), entry("b", "c")]).unwrap();
        assert_eq!(out, "bc");
    }

    #[test]
    fn english_text_is_not_pinyin() {
        let out = apply("x", &[entry("x", "Xian Jiao")]).unwrap();
        assert_eq!(out, "Xian Jiao");
    }

    #[test]
    fn pinyin_replacement_uses_unambiguous_homophones() {
        let out = apply("都城", &[entry("都城", "dū chéng")]).unwrap();
        assert_eq!(out, "督成");
        let out = apply("都城", &[entry("都城", "du1 cheng2")]).unwrap();
        assert_eq!(out, "督成");
        // Explicit braces also mark pinyin.
        let out = apply("都城", &[entry("都城", "{du1 cheng2}")]).unwrap();
        assert_eq!(out, "督成");
    }

    #[test]
    fn pinyin_uses_the_manual_e1_homophone_for_polyphonic_a() {
        // 阿 is ā/ē and therefore absent from the generated table; 婀 is the
        // manual exception that lets pinyin force the ē reading.
        let out = apply("阿谀奉承", &[entry("阿谀", "ē yú")]).unwrap();
        assert_eq!(out, "婀鱼奉承");
    }

    #[test]
    fn pinyin_replacement_rejects_a_syllable_count_mismatch() {
        assert!(apply("都城", &[entry("都城", "dū")]).is_err());
    }

    #[test]
    fn inline_annotation_applies_to_the_preceding_characters() {
        let out = apply("都{dū}城", &[]).unwrap();
        assert_eq!(out, "督城");
        let out = apply("都{dōu}是", &[]).unwrap();
        assert_eq!(out, "兜是");
        let out = apply("都城{dū chéng}很大", &[]).unwrap();
        assert_eq!(out, "督成很大");
    }

    #[test]
    fn inline_annotation_keeps_uncovered_syllables() {
        // shuō has no single-reading common homophone; the character stays.
        assert_eq!(apply("说{shuō}", &[]).unwrap(), "说");
    }

    #[test]
    fn annotations_are_stripped_for_display() {
        assert_eq!(strip_annotations("都{dū}城很大"), "都城很大");
        assert_eq!(strip_annotations("都城{dū chéng}很大"), "都城很大");
        // Braces that are not a pinyin annotation survive.
        assert_eq!(strip_annotations("用 {a, b} 表示"), "用 {a, b} 表示");
    }

    #[test]
    fn parses_tone_marks_numbers_and_apostrophes() {
        assert_eq!(parse_pinyin("dū chéng").unwrap(), vec!["du1", "cheng2"]);
        assert_eq!(parse_pinyin("du1 cheng2").unwrap(), vec!["du1", "cheng2"]);
        assert_eq!(parse_pinyin("xi'an").unwrap(), vec!["xi5", "an5"]);
        assert_eq!(parse_pinyin("lü4").unwrap(), vec!["lü4"]);
        assert_eq!(parse_pinyin("lv4").unwrap(), vec!["lü4"]);
        assert!(parse_pinyin("do1u").is_none());
    }

    #[test]
    fn sanitize_trims_drops_and_caps() {
        let mut list = vec![entry("  都  ", "  兜  "), entry("   ", "x")];
        list.extend((0..MAX_REPLACEMENTS).map(|i| entry(&format!("w{i}"), "x")));
        sanitize(&mut list);
        assert_eq!(list[0], entry("都", "兜"));
        assert!(list.iter().all(|e| !e.from.trim().is_empty()));
        assert_eq!(list.len(), MAX_REPLACEMENTS);
    }
}
