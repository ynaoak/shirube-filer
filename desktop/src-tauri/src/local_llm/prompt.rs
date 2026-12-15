//! エージェントの system prompt と最初の依頼メッセージ。
//!
//! system prompt は会話の先頭で一度だけ使い、以後書き換えない（KV キャッシュを使い回すため）。
//! 道具の説明は dispatch の JSON Schema から組み立てる。

use crate::organize::dispatch::organize_tool_schemas;
use serde_json::Value;

/// 依頼を終えるための道具名（dispatch の道具には無い、エージェントだけのもの）。
pub const FINISH_TOOL: &str = "finish";

/// 依頼文から system prompt の言語を決める。かな・漢字を含めば "ja"、それ以外は "en"。
pub fn prompt_lang(request: &str) -> &'static str {
    let japanese = request.chars().any(|c| {
        matches!(c as u32,
            0x3040..=0x30FF   // ひらがな・カタカナ
            | 0x3400..=0x4DBF // CJK 統合漢字拡張 A
            | 0x4E00..=0x9FFF // CJK 統合漢字
            | 0xFF66..=0xFF9F // 半角カタカナ
        )
    });
    if japanese {
        "ja"
    } else {
        "en"
    }
}

/// 道具の説明・進め方・規則優先・ファイル名の扱いを含む system prompt。`lang` が "ja" なら日本語、他は英語。
pub fn system_prompt(lang: &str) -> String {
    let ja = lang == "ja";
    let mut out = String::new();
    if ja {
        out.push_str(
            "あなたはフォルダ整理の助手です。フォルダ直下のファイルをサブフォルダに振り分ける整理案を、\
             道具を 1 つずつ呼んで組み立てます。ファイルはまだ動かしません（案を作るだけ）。\n\n\
             # 応答の形\n\
             毎回、次の形の JSON を 1 個だけ出力してください。説明文は書きません。\n\
             {\"tool\": \"道具名\", \"args\": {引数}}\n\
             道具の結果は次のメッセージで <tool_response> … </tool_response> に入って届きます。\
             失敗したら \"Error: …\" が届くので、内容を読んで直してから呼び直してください。\n\n\
             # 道具\n",
        );
    } else {
        out.push_str(
            "You are a folder organizing assistant. You build a plan that sorts the files directly \
             inside a folder into subfolders, by calling tools one at a time. Nothing is moved yet \
             (you only draft the plan).\n\n\
             # Response format\n\
             Every time, output exactly one JSON object of this form and nothing else:\n\
             {\"tool\": \"tool name\", \"args\": {arguments}}\n\
             The tool result arrives in the next message inside <tool_response> … </tool_response>. \
             On failure you get \"Error: …\"; read it, fix the call and try again.\n\n\
             # Tools\n",
        );
    }
    for (name, description, schema) in organize_tool_schemas() {
        out.push_str(&format!("- {name} {}: {description}\n", describe_args(&schema)));
    }
    if ja {
        out.push_str(&format!("- {FINISH_TOOL} {{}}: 整理案ができたら呼んで終了します。\n\n"));
        out.push_str(
            "# 進め方\n\
             1. ユーザーの依頼を最優先します。依頼に書かれた分け方・フォルダ名に従ってください。\n\
             2. まず summarize で全体（件数・拡張子・名前の例）を見ます。\n\
             3. 拡張子や名前のパターンでまとめて片付くものは add_rule で規則にします（1 件ずつ assign するより優先）。\n\
             4. 残りを list_files（unassignedOnly: true）で確認し、assign で個別に振り分けます。\n\
             5. preview で結果を確認し、問題があれば直します。\n\
             6. 終わったら finish を呼びます。\n\n\
             # 規則\n\
             - ファイル名を作り出さないでください。names には道具の結果に出てきた名前を一字一句そのまま使います\
             （日本語や空白・記号を含む名前もそのまま）。\n\
             - フォルダ名は短く分かりやすく（例: \"画像\"、\"書類/2024\"）。依頼文と同じ言語にします。\n\
             - 同じ失敗を繰り返さないでください。\n",
        );
    } else {
        out.push_str(&format!("- {FINISH_TOOL} {{}}: Call this when the plan is ready, to finish.\n\n"));
        out.push_str(
            "# How to proceed\n\
             1. The user's request comes first. Follow the grouping and folder names it asks for.\n\
             2. Start with summarize to see the overview (count, extensions, sample names).\n\
             3. Use add_rule for anything an extension or name pattern covers in bulk (prefer this over \
             assigning files one by one).\n\
             4. Check the rest with list_files (unassignedOnly: true) and place them with assign.\n\
             5. Check the result with preview and fix problems.\n\
             6. Call finish when done.\n\n\
             # Rules\n\
             - Never invent file names. In names, use names exactly as they appear in tool results \
             (including Japanese, spaces and symbols).\n\
             - Keep folder names short and clear (e.g. \"Images\", \"Documents/2024\"), in the language of the request.\n\
             - Do not repeat the same failing call.\n",
        );
    }
    out
}

/// 最初の user メッセージ（依頼文）。
pub fn request_message(lang: &str, request: &str) -> String {
    let request = request.trim();
    if lang == "ja" {
        let request = if request.is_empty() { "（指定なし。種類や名前で分かりやすく分けてください）" } else { request };
        format!("整理の依頼: {request}\n\nまず summarize を呼んでください。")
    } else {
        let request = if request.is_empty() { "(none given; group the files clearly by type or name)" } else { request };
        format!("Request: {request}\n\nStart by calling summarize.")
    }
}

/// JSON Schema の properties を `{name: type, opt?: type}` の短い形にする。
fn describe_args(schema: &Value) -> String {
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = schema["properties"].as_object() else { return "{}".to_string() };
    let args: Vec<String> = props
        .iter()
        .map(|(name, p)| {
            let ty = match p["type"].as_str() {
                Some("array") => format!("{}[]", p["items"]["type"].as_str().unwrap_or("any")),
                Some(t) => t.to_string(),
                None => "any".to_string(),
            };
            let opt = if required.contains(&name.as_str()) { "" } else { "?" };
            match p["description"].as_str() {
                Some(d) => format!("{name}{opt}: {ty} ({d})"),
                None => format!("{name}{opt}: {ty}"),
            }
        })
        .collect();
    format!("{{{}}}", args.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::dispatch::ORGANIZE_TOOLS;

    #[test]
    fn prompt_lang_detects_japanese() {
        assert_eq!(prompt_lang("写真を年ごとに分けて"), "ja");
        assert_eq!(prompt_lang("ｶﾒﾗ"), "ja");
        assert_eq!(prompt_lang("sort photos by year"), "en");
        assert_eq!(prompt_lang(""), "en");
    }

    #[test]
    fn system_prompt_describes_every_tool_and_finish() {
        for lang in ["ja", "en"] {
            let p = system_prompt(lang);
            for tool in ORGANIZE_TOOLS.iter().chain(&[FINISH_TOOL]) {
                assert!(p.contains(&format!("- {tool} {{")), "{lang}: {tool} missing:\n{p}");
            }
            // 引数の説明（必須・任意・型）が入る
            assert!(p.contains("dest: string"), "{p}");
            assert!(p.contains("unassignedOnly?: boolean"), "{p}");
            assert!(p.contains("extensions?: string[]"), "{p}");
            assert!(p.contains(r#"{"tool": "#), "{p}");
        }
    }

    #[test]
    fn system_prompt_language_and_procedure() {
        let ja = system_prompt("ja");
        assert!(ja.contains("最優先"));
        assert!(ja.contains("ファイル名を作り出さない"));
        assert!(ja.contains("フォルダ名は短く"));
        let order = ["summarize で", "add_rule で", "unassignedOnly: true", "preview で", "finish を呼びます"];
        let positions: Vec<usize> = order.iter().map(|s| ja.find(s).unwrap_or_else(|| panic!("{s}"))).collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");

        let en = system_prompt("en");
        assert!(en.contains("request comes first"));
        assert!(en.contains("Never invent file names"));
        assert!(en.contains("Keep folder names short"));
        assert!(!en.contains("最優先"));
        assert_eq!(system_prompt("fr"), en);
    }

    #[test]
    fn request_message_includes_request_or_default() {
        assert!(request_message("ja", "写真を分けて").contains("写真を分けて"));
        assert!(request_message("ja", "  ").contains("指定なし"));
        assert!(request_message("en", "by year").contains("Request: by year"));
        assert!(request_message("en", "").contains("none given"));
    }
}
