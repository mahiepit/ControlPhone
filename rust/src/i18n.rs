use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::{Mutex, RwLock};
use regex::Regex;

use crate::win32::{detect_ui_lang, find_asset};

pub const LANGS: &[(&str, &str)] = &[
    ("vi", "Tiếng Việt"),
    ("en", "English"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("de", "Deutsch"),
    ("fr", "Français"),
];

struct PatternEntry {
    re: Regex,
    order: Vec<String>,
    out: String,
}

struct I18nState {
    lang: String,
    dict: HashMap<String, String>,
    patterns: Vec<PatternEntry>,
    dyn_cache: Mutex<HashMap<String, Option<String>>>,
}

static STATE: OnceLock<RwLock<I18nState>> = OnceLock::new();

fn state() -> &'static RwLock<I18nState> {
    STATE.get_or_init(|| {
        RwLock::new(I18nState {
            lang: "vi".to_string(),
            dict: HashMap::new(),
            patterns: Vec::new(),
            dyn_cache: Mutex::new(HashMap::new()),
        })
    })
}

fn vi_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[ăâđêôơưàảãáạằẳẵắặầẩẫấậèẻẽéẹềểễếệìỉĩíịòỏõóọồổỗốộờởỡớợùủũúụừửữứựỳỷỹýỵ]")
            .unwrap()
    })
}

pub fn current_lang() -> String {
    state().read().lang.clone()
}

pub fn init(preferred: Option<&str>) {
    let chosen = preferred
        .filter(|p| LANGS.iter().any(|(c, _)| c == p))
        .map(|s| s.to_string())
        .unwrap_or_else(detect_ui_lang);

    if chosen == "vi" {
        let mut g = state().write();
        g.lang = "vi".to_string();
        g.dict.clear();
        g.patterns.clear();
        g.dyn_cache.lock().clear();
        return;
    }

    let rel1 = format!("lang/{chosen}.js");
    let rel2 = format!("public/js/lang/{chosen}.js");
    let mut dict: HashMap<String, String> = HashMap::new();
    let mut patterns: Vec<PatternEntry> = Vec::new();

    if let Some(path) = find_asset(&[&rel1, &rel2]) {
        if let Ok(txt) = std::fs::read_to_string(path) {
            if let (Some(l), Some(r)) = (txt.find('{'), txt.rfind('}')) {
                if l < r {
                    let raw = &txt[l..=r];
                    let trailing = Regex::new(r",\s*}$").unwrap();
                    let json = trailing.replace(raw, "}");
                    if let Ok(parsed) = serde_json::from_str::<HashMap<String, String>>(&json) {
                        let placeholder_re = Regex::new(r"\{\d+\}").unwrap();
                        let esc_ph_re = Regex::new(r"\\\{(\d+)\\\}").unwrap();
                        let mut pat_src: Vec<(&String, &String)> = parsed
                            .iter()
                            .filter(|(k, v)| !v.is_empty() && placeholder_re.is_match(k))
                            .collect();
                        pat_src.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
                        for (k, v) in pat_src {
                            let escaped = regex::escape(k);
                            let mut order = Vec::new();
                            let mut built = String::from("^");
                            let mut last = 0;
                            for cap in esc_ph_re.captures_iter(&escaped) {
                                let m = cap.get(0).unwrap();
                                built.push_str(&escaped[last..m.start()]);
                                order.push(cap[1].to_string());
                                built.push_str(r"([\s\S]*?)");
                                last = m.end();
                            }
                            built.push_str(&escaped[last..]);
                            built.push('$');
                            if let Ok(re) = Regex::new(&built) {
                                patterns.push(PatternEntry {
                                    re,
                                    order,
                                    out: v.clone(),
                                });
                            }
                        }
                        dict = parsed;
                    }
                }
            }
        }
    }

    let mut g = state().write();
    g.lang = chosen;
    g.dict = dict;
    g.patterns = patterns;
    g.dyn_cache.lock().clear();
}

fn dynamic_match_uncached(st: &I18nState, text: &str, depth: u8) -> Option<String> {
    if depth >= 3 || text.is_empty() || text.len() > 360 || !vi_regex().is_match(text) {
        return None;
    }
    static OUT_PH: OnceLock<Regex> = OnceLock::new();
    let out_ph = OUT_PH.get_or_init(|| Regex::new(r"\{(\d+)\}").unwrap());

    for p in &st.patterns {
        if let Some(caps) = p.re.captures(text) {
            let mut vals: HashMap<&str, &str> = HashMap::new();
            for (idx, key) in p.order.iter().enumerate() {
                if let Some(m) = caps.get(idx + 1) {
                    vals.insert(key.as_str(), m.as_str());
                }
            }
            let replaced = out_ph.replace_all(&p.out, |c: &regex::Captures| {
                let k = &c[1];
                if let Some(&v) = vals.get(k) {
                    if vi_regex().is_match(v) {
                        let vt = v.trim();
                        if let Some(hit) = st.dict.get(vt) {
                            if !hit.is_empty() {
                                return hit.clone();
                            }
                        }
                        if vt != text {
                            if let Some(dyn_hit) = dynamic_match_uncached(st, vt, depth + 1) {
                                return dyn_hit;
                            }
                        }
                    }
                    v.to_string()
                } else {
                    c[0].to_string()
                }
            });
            return Some(replaced.into_owned());
        }
    }
    None
}

fn dynamic_match_cached(st: &I18nState, text: &str) -> Option<String> {
    if text.is_empty() || text.len() > 360 || !vi_regex().is_match(text) {
        return None;
    }
    {
        let cache = st.dyn_cache.lock();
        if let Some(res) = cache.get(text) {
            return res.clone();
        }
    }
    let computed = dynamic_match_uncached(st, text, 0);
    {
        let mut cache = st.dyn_cache.lock();
        if cache.len() >= 2048 {
            cache.clear();
        }
        cache.insert(text.to_string(), computed.clone());
    }
    computed
}

/// Thay `{0}`, `{1}`... trực tiếp không dùng Regex (cực nhanh trong vòng vẽ 60fps!).
fn substitute_args(template: &str, args: &[&dyn std::fmt::Display]) -> String {
    if args.is_empty() || !template.contains('{') {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len() + 16);
    let bytes = template.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'}' {
                if let Ok(idx) = template[i + 1..j].parse::<usize>() {
                    if idx < args.len() {
                        out.push_str(&template[last..i]);
                        use std::fmt::Write;
                        let _ = write!(&mut out, "{}", args[idx]);
                        i = j + 1;
                        last = i;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    if last == 0 {
        return template.to_string();
    }
    out.push_str(&template[last..]);
    out
}

/// Dịch câu tĩnh hoặc câu đã chèn sẵn chuỗi.
pub fn t(text: &str) -> String {
    t_args(text, &[])
}

/// Dịch câu có tham số `{0}`, `{1}`...
pub fn t_args(text: &str, args: &[&dyn std::fmt::Display]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let st = state().read();
    if st.lang == "vi" {
        drop(st);
        return substitute_args(text, args);
    }

    let mut translated: Option<String> = None;
    if let Some(hit) = st.dict.get(text) {
        if !hit.is_empty() {
            translated = Some(hit.clone());
        }
    }
    if translated.is_none() {
        let core = text.trim();
        if core != text {
            if let Some(hit2) = st.dict.get(core) {
                if !hit2.is_empty() {
                    translated = Some(text.replacen(core, hit2, 1));
                }
            } else if args.is_empty() {
                if let Some(d) = dynamic_match_cached(&st, core) {
                    translated = Some(text.replacen(core, &d, 1));
                }
            }
        } else if args.is_empty() {
            translated = dynamic_match_cached(&st, text);
        }
    }
    drop(st);

    let base = translated.as_deref().unwrap_or(text);
    substitute_args(base, args)
}

#[macro_export]
macro_rules! tr {
    ($s:expr) => {
        $crate::i18n::t($s)
    };
    ($s:expr, $($arg:expr),+ $(,)?) => {
        $crate::i18n::t_args($s, &[$(&$arg as &dyn std::fmt::Display),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_static_and_parameterized_keys_to_english() {
        for code in ["en", "de", "fr", "zh-CN", "zh-TW"] {
            init(Some(code));
            assert_eq!(current_lang(), code);
            let s1 = crate::tr!("Đang xem ở màn hình lớn");
            assert_ne!(
                s1, "Đang xem ở màn hình lớn",
                "failed static translation for {code}"
            );
            let s2 = crate::tr!("Đã chọn {0} máy", 3);
            assert!(s2.contains('3'), "missing parameter for {code}: {s2}");
            assert_ne!(
                s2, "Đã chọn 3 máy",
                "failed parameterized translation for {code}"
            );
            // Kiểm tra chuỗi động có sẵn biến + khoảng trắng 2 đầu
            let s3 = crate::tr!("  Đã chọn 7 máy  ");
            assert!(s3.contains('7') && !s3.contains("máy"), "padded dynamic {code}: {s3}");
        }
        init(Some("vi"));
        assert_eq!(crate::tr!("Đã chọn {0} máy", 5), "Đã chọn 5 máy");
    }
}
