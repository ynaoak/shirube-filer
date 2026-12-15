//! 振り分け規則（条件 → 行き先・リネーム）とリネーム・テンプレート展開。

use super::model::Entry;
use chrono::{Datelike, TimeZone, Timelike};
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleCond {
    /// 小文字・ドットなし。空 = 絞らない
    pub extensions: Vec<String>,
    /// `*` と `?` のみ。大小無視
    pub name_glob: Option<String>,
    /// regex クレートの構文（大小無視は呼び出し側で `(?i)`）
    pub name_regex: Option<String>,
    pub modified_after: Option<u64>,
    pub modified_before: Option<u64>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub cond: RuleCond,
    /// 相対・検証済み
    pub dest: String,
    pub rename: Option<String>,
}

/// `*`（0 文字以上）と `?`（1 文字）のみのワイルドカード照合。大小無視、全体一致。
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || (p[pi] != '*' && p[pi] == t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// ファイルのみ対象。すべての指定条件の AND。不正な正規表現は一致しない扱い。
pub fn rule_matches(rule: &Rule, e: &Entry) -> bool {
    if e.is_dir {
        return false;
    }
    let c = &rule.cond;
    if !c.extensions.is_empty() {
        let ext = e.extension.as_deref().unwrap_or("").to_lowercase();
        if !c.extensions.iter().any(|x| x.to_lowercase() == ext) {
            return false;
        }
    }
    if let Some(g) = &c.name_glob {
        if !glob_match(g, &e.name) {
            return false;
        }
    }
    if let Some(r) = &c.name_regex {
        match Regex::new(r) {
            Ok(re) if re.is_match(&e.name) => {}
            _ => return false,
        }
    }
    if c.modified_after.is_some() || c.modified_before.is_some() {
        let Some(m) = e.modified else { return false };
        if c.modified_after.is_some_and(|a| m < a) || c.modified_before.is_some_and(|b| m > b) {
            return false;
        }
    }
    if c.min_size.is_some_and(|s| e.size < s) || c.max_size.is_some_and(|s| e.size > s) {
        return false;
    }
    true
}

/// (年, 月, 日, 時, 分)
type DateParts = (i32, u32, u32, u32, u32);

fn local_parts(secs: u64) -> Option<DateParts> {
    let dt = chrono::Local.timestamp_opt(i64::try_from(secs).ok()?, 0).single()?;
    Some((dt.year(), dt.month(), dt.day(), dt.hour(), dt.minute()))
}

/// テンプレートを展開する。`{name}` `{ext}` `{modified:FMT}` `{n}`。
/// 結果に拡張子が無ければ元の拡張子を付ける。
pub fn expand_template(tpl: &str, e: &Entry, n: usize) -> Result<String, String> {
    expand_template_with(tpl, e, n, local_parts)
}

fn expand_template_with(
    tpl: &str,
    e: &Entry,
    n: usize,
    to_parts: impl Fn(u64) -> Option<DateParts>,
) -> Result<String, String> {
    let ext = e.extension.clone().unwrap_or_default();
    let suffix = format!(".{ext}");
    let stem = if !ext.is_empty()
        && e.name.to_lowercase().ends_with(&suffix.to_lowercase())
    {
        // 元名の拡張子は大小が異なりうるので、長さで切る（全角小文字化で長さが変わる場合は触らない）
        let cut = e.name.len() - suffix.len();
        e.name.get(..cut).unwrap_or(&e.name).to_string()
    } else {
        e.name.clone()
    };

    let mut out = String::new();
    let mut rest = tpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after
            .find('}')
            .ok_or_else(|| format!("テンプレートの {{ が閉じられていません: {tpl}"))?;
        let key = &after[..end];
        match key {
            "name" => out.push_str(&stem),
            "ext" => out.push_str(&ext),
            "n" => out.push_str(&n.to_string()),
            _ => match key.strip_prefix("modified:") {
                Some(fmt) => {
                    let (y, mo, d, h, mi) = e
                        .modified
                        .and_then(&to_parts)
                        .ok_or_else(|| "更新日時を取得できません".to_string())?;
                    out.push_str(
                        &fmt.replace("YYYY", &format!("{y:04}"))
                            .replace("MM", &format!("{mo:02}"))
                            .replace("DD", &format!("{d:02}"))
                            .replace("hh", &format!("{h:02}"))
                            .replace("mm", &format!("{mi:02}")),
                    );
                }
                None => return Err(format!("未知のテンプレート項目: {{{key}}}")),
            },
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);

    if !ext.is_empty() && !out.to_lowercase().ends_with(&suffix.to_lowercase()) {
        out.push_str(&suffix);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, ext: Option<&str>, modified: Option<u64>) -> Entry {
        Entry {
            name: name.into(),
            path: format!("/r/{name}"),
            is_dir: false,
            size: 100,
            modified,
            extension: ext.map(String::from),
        }
    }

    fn rule(cond: RuleCond) -> Rule {
        Rule { id: "r".into(), cond, dest: "d".into(), rename: None }
    }

    /// 2026-11-05 12:00:00 UTC
    const NOON: u64 = 1_793_880_000;

    fn utc(secs: u64) -> Option<DateParts> {
        let dt = chrono::DateTime::from_timestamp(secs as i64, 0)?;
        Some((dt.year(), dt.month(), dt.day(), dt.hour(), dt.minute()))
    }

    #[test]
    fn matches_ext_and_glob_case_insensitive() {
        let e = entry("IMG_001.JPG", Some("jpg"), None);
        let r = rule(RuleCond {
            extensions: vec!["jpg".into()],
            name_glob: Some("img_*".into()),
            ..Default::default()
        });
        assert!(rule_matches(&r, &e));
        let r2 = rule(RuleCond { name_glob: Some("img_?.jpg".into()), ..Default::default() });
        assert!(!rule_matches(&r2, &e));
        let r3 = rule(RuleCond { extensions: vec!["png".into()], ..Default::default() });
        assert!(!rule_matches(&r3, &e));
    }

    #[test]
    fn matches_regex_size_modified_and_dirs() {
        let e = entry("report-2026.pdf", Some("pdf"), Some(NOON));
        let ok = rule(RuleCond {
            name_regex: Some(r"(?i)^REPORT-\d{4}".into()),
            min_size: Some(100),
            max_size: Some(100),
            modified_after: Some(NOON - 1),
            modified_before: Some(NOON + 1),
            ..Default::default()
        });
        assert!(rule_matches(&ok, &e));
        let too_old = rule(RuleCond { modified_after: Some(NOON + 1), ..Default::default() });
        assert!(!rule_matches(&too_old, &e));
        let bad_re = rule(RuleCond { name_regex: Some("(".into()), ..Default::default() });
        assert!(!rule_matches(&bad_re, &e));
        let mut d = e.clone();
        d.is_dir = true;
        assert!(!rule_matches(&rule(RuleCond::default()), &d));
    }

    #[test]
    fn template_expands() {
        let e = entry("scan.pdf", Some("pdf"), Some(NOON));
        let x = |t: &str, n| expand_template_with(t, &e, n, utc);
        assert_eq!(x("{modified:YYYY-MM-DD}_{name}", 1).unwrap(), "2026-11-05_scan.pdf");
        assert_eq!(x("請求書_{n}", 3).unwrap(), "請求書_3.pdf");
        assert_eq!(x("{modified:hh}{modified:mm}.{ext}", 1).unwrap(), "1200.pdf");
        assert_eq!(x("{name}_copy.txt", 1).unwrap(), "scan_copy.txt.pdf");
        assert!(x("{bogus}", 1).is_err());
        assert!(x("{name", 1).is_err());
        let none = entry("a.pdf", Some("pdf"), None);
        assert!(expand_template_with("{modified:YYYY}", &none, 1, utc).is_err());
    }

    #[test]
    fn template_keeps_original_extension_when_result_has_dots() {
        let e = entry("report.v2.pdf", Some("pdf"), Some(NOON));
        assert_eq!(
            expand_template_with("{name}_{n}", &e, 1, utc).unwrap(),
            "report.v2_1.pdf"
        );
        let e = entry("scan.pdf", Some("pdf"), Some(NOON));
        assert_eq!(
            expand_template_with("{modified:YYYY.MM.DD}_x", &e, 1, utc).unwrap(),
            "2026.11.05_x.pdf"
        );
        let e = entry("IMG.JPG", Some("jpg"), None);
        assert_eq!(expand_template("{name}.jpg", &e, 1).unwrap(), "IMG.jpg");
    }

    #[test]
    fn template_without_extension_file() {
        let e = entry("Makefile", None, None);
        assert_eq!(expand_template("{name}_{n}", &e, 2).unwrap(), "Makefile_2");
    }
}
