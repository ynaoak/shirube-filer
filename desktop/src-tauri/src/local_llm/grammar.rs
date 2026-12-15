//! 道具呼び出しの文法（GBNF）。応答を `{"tool": <道具名>, "args": <JSON オブジェクト>}` の 1 個だけに縛る。
//!
//! - `args` は汎用の JSON オブジェクト（中身の検証は dispatch 側で行う）。
//! - 文字列は制御文字・`"`・`\` 以外の任意の文字（日本語など UTF-8 全般）とエスケープを許す。
//! - 空白は区切りごとに最大 2 文字までに抑え、小さいモデルが改行を延々と出し続けるのを防ぐ。
//! - 先頭は `{`、末尾は `}` で前後に空白を出させない（会話に戻した時にテンプレートの trim で
//!   本文が変わらず、KV キャッシュの先頭一致が崩れないようにするため）。

/// `tools` のいずれかを `tool` に取る道具呼び出し 1 個の GBNF。
pub fn tool_call_grammar(tools: &[&str]) -> String {
    let names = tools
        .iter()
        .map(|t| {
            debug_assert!(t.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "tool name {t}");
            format!("\"\\\"{t}\\\"\"")
        })
        .collect::<Vec<_>>()
        .join(" | ");
    format!(
        r#"root ::= "{{" ws "\"tool\"" ws ":" ws tool ws "," ws "\"args\"" ws ":" ws object ws "}}"
tool ::= {names}
value ::= object | array | string | number | "true" | "false" | "null"
object ::= "{{" ws ( string ws ":" ws value ( ws "," ws string ws ":" ws value )* )? ws "}}"
array ::= "[" ws ( value ( ws "," ws value )* )? ws "]"
string ::= "\"" ( [^"\\\x7F\x00-\x1F] | "\\" ( ["\\/bfnrt] | "u" [0-9a-fA-F]{{4}} ) )* "\""
number ::= "-"? ( "0" | [1-9] [0-9]{{0,15}} ) ( "." [0-9]+ )? ( [eE] [-+]? [0-9]+ )?
ws ::= [ \t\n]{{0,2}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const TOOLS: &[&str] = &["summarize", "add_rule", "finish"];

    /// 規則名（`name ::= …`）の一覧と、右辺で参照される規則名の一覧を返す（文字列・文字クラスの中は除く）。
    fn rule_names(grammar: &str) -> (Vec<String>, HashSet<String>) {
        let mut defined = Vec::new();
        let mut referenced = HashSet::new();
        for line in grammar.lines().filter(|l| !l.trim().is_empty()) {
            let (lhs, rhs) = line.split_once("::=").expect("every line is a rule");
            defined.push(lhs.trim().to_string());
            let mut chars = rhs.chars().peekable();
            let mut word = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' | '[' => {
                        let close = if c == '"' { '"' } else { ']' };
                        while let Some(d) = chars.next() {
                            if d == '\\' {
                                chars.next();
                            } else if d == close {
                                break;
                            }
                        }
                    }
                    '{' => {
                        // 繰り返し回数 {m,n}
                        for d in chars.by_ref() {
                            if d == '}' {
                                break;
                            }
                        }
                    }
                    c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => {
                        word.push(c);
                        if !chars.peek().is_some_and(|n| n.is_ascii_alphanumeric() || *n == '_' || *n == '-') {
                            referenced.insert(std::mem::take(&mut word));
                        }
                    }
                    _ => {}
                }
            }
        }
        (defined, referenced)
    }

    #[test]
    fn grammar_defines_every_referenced_rule_once() {
        let g = tool_call_grammar(TOOLS);
        let (defined, referenced) = rule_names(&g);
        assert_eq!(defined.first().map(String::as_str), Some("root"), "{g}");
        let unique: HashSet<&String> = defined.iter().collect();
        assert_eq!(unique.len(), defined.len(), "duplicate rule in {g}");
        for r in &referenced {
            assert!(defined.contains(r), "rule {r} is referenced but not defined:\n{g}");
        }
    }

    #[test]
    fn tool_rule_lists_exactly_the_given_tools() {
        let g = tool_call_grammar(TOOLS);
        let tool_line = g.lines().find(|l| l.starts_with("tool ::=")).unwrap();
        assert_eq!(tool_line, r#"tool ::= "\"summarize\"" | "\"add_rule\"" | "\"finish\"""#);
    }

    #[test]
    fn root_starts_and_ends_with_braces_without_outer_whitespace() {
        let g = tool_call_grammar(TOOLS);
        let root = g.lines().next().unwrap();
        assert!(root.starts_with(r#"root ::= "{" ws "\"tool\"""#), "{root}");
        assert!(root.ends_with(r#"ws object ws "}""#), "{root}");
    }

    #[test]
    fn strings_allow_any_non_control_character() {
        // 否定の文字クラスなので日本語（UTF-8 の多バイト文字）も通る。
        let g = tool_call_grammar(TOOLS);
        assert!(g.contains(r#"[^"\\\x7F\x00-\x1F]"#), "{g}");
        assert!(g.contains(r#"ws ::= [ \t\n]{0,2}"#), "{g}");
    }
}
