use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::RwLock;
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
}

static STATE: OnceLock<RwLock<I18nState>> = OnceLock::new();

fn state() -> &'static RwLock<I18nState> {
    STATE.get_or_init(|| {
        RwLock::new(I18nState {
            lang: "vi".to_string(),
            dict: HashMap::new(),
            patterns: Vec::new(),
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
                        let esc_ph_re = Regex::new(r"\\\{(\d+)\}").unwrap();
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
}

fn dynamic_match(st: &I18nState, text: &str) -> Option<String> {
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
                        if let Some(dyn_hit) = dynamic_match(st, vt) {
                            return dyn_hit;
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
    let mut out = text.to_string();
    if st.lang != "vi" {
        if let Some(hit) = st.dict.get(text) {
            if !hit.is_empty() {
                out = hit.clone();
            }
        } else {
            let core = text.trim();
            if core != text {
                if let Some(hit2) = st.dict.get(core) {
                    if !hit2.is_empty() {
                        out = text.replacen(core, hit2, 1);
                    }
                }
            } else if args.is_empty() {
                if let Some(d) = dynamic_match(&st, text) {
                    out = d;
                }
            }
        }
    }
    drop(st);

    if args.is_empty() {
        return out;
    }
    static ARG_RE: OnceLock<Regex> = OnceLock::new();
    let arg_re = ARG_RE.get_or_init(|| Regex::new(r"\{(\d+)\}").unwrap());
    arg_re
        .replace_all(&out, |c: &regex::Captures| {
            if let Ok(i) = c[1].parse::<usize>() {
                if i < args.len() {
                    return args[i].to_string();
                }
            }
            c[0].to_string()
        })
        .into_owned()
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
            assert_ne!(s1, "Đang xem ở màn hình lớn", "failed static translation for {code}");
            let s2 = crate::tr!("Đã chọn {0} máy", 3);
            assert!(s2.contains('3'), "missing parameter for {code}: {s2}");
            assert_ne!(s2, "Đã chọn 3 máy", "failed parameterized translation for {code}");
        }
        init(Some("vi"));
        assert_eq!(crate::tr!("Đã chọn {0} máy", 5), "Đã chọn 5 máy");
    }
}
