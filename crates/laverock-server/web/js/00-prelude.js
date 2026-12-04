const $ = (id) => document.getElementById(id);

// Ad-hoc pronunciation overrides, one `原文 => 替换` per line. They are sent
// to the engine in place of the displayed text; see pronounce.rs on the
// server. Blank lines and `#` comments are ignored.
function parsePronunciations(raw) {
  const out = [];
  for (const line of String(raw || '').split('\n')) {
    const text = line.trim();
    if (!text || text.startsWith('#')) continue;
    const at = text.indexOf('=>');
    if (at < 0) continue;
    const from = text.slice(0, at).trim();
    if (!from) continue;
    out.push({ from, to: text.slice(at + 2).trim() });
  }
  return out;
}

function formatPronunciations(list) {
  return (list || []).map((entry) => `${entry.from} => ${entry.to}`).join('\n');
}

const PAGES = [{{page_ids}}];
const HF_PRESETS = [
  { value: '', labelKey: 'preset.official.hf' },
  { value: 'https://hf-mirror.com', labelKey: 'preset.cn' },
];
const PIP_PRESETS = [
  { value: '', labelKey: 'preset.official.pip' },
  { value: 'https://pypi.tuna.tsinghua.edu.cn/simple', label: '清华 TUNA' },
  { value: 'https://mirrors.aliyun.com/pypi/simple/', label: '阿里云' },
];
