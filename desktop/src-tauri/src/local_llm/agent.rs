//! エージェント（道具呼び出しループ）。ローカル LLM に整理用の道具を 1 つずつ呼ばせて、
//! PlanSession に整理案を組み立てる。終了後にセッションからプランを作るのは呼び出し側。
//!
//! - 応答は文法（grammar.rs）で `{"tool": …, "args": {…}}` の 1 個に縛り、`finish` で終える。
//! - 道具の結果（成功の JSON かエラー文）は `<tool_response>` で包んで user ロールで返す。
//!   結果の本文は 4,000 文字で切り詰める。一覧（`items` と `offset` を持つ結果。list_files）は途中で
//!   切らずに収まる行数まで減らし、`shown` と `nextOffset` を付けて続きを取れるようにする。
//! - 会話は追記だけで伸ばす（毎ターン前の部分を書き換えない）。エンジンは前回と共通する先頭部分の
//!   KV キャッシュを使い回すので、ハイブリッド型（Qwen3.6 等、巻き戻すと全部作り直しになる）でも
//!   ほとんどのターンは差分の評価だけで済む。
//! - 会話がコンテキスト長の 75% を超えたら、古い道具結果の本文を「(省略)」に一度にまとめて置き換える
//!   （system・依頼文・直近 6 往復は残す）。それでも収まらない時だけ直近の結果も古い順に省略する。
//!   省略する往復のアシスタントの呼び出しも、道具名だけ残して引数を「(省略)」にする。
//! - エンジンのエラー（応答が上限トークン数で途中切れ等）では、同じ会話でやり直すと貪欲法で同じ結果に
//!   なるので、アシスタントの代わりの短い文と、直し方つきのエラーを会話に足してから次へ進む。
//!   会話がコンテキストに収まらず、もう省略できるものが無ければ `Done{contextFull}` で終える。
//! - 同じエラーが 3 回連続、ステップ上限、タイムアウトで `Done{reason}` を出して Ok で終わる。
//!   キャンセルは Err("cancelled")。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::engine::{ChatEngine, ChatMessage, CANCELLED, ERR_CONTEXT_FULL, ERR_REPLY_CUT_OFF};
use super::grammar::tool_call_grammar;
use super::prompt::{prompt_lang, request_message, system_prompt, FINISH_TOOL};
use super::template::{TOOL_RESPONSE_CLOSE, TOOL_RESPONSE_OPEN};
use crate::organize::dispatch::{call_organize_tool, ORGANIZE_TOOLS};
use crate::organize::session::PlanSession;

/// エージェントの上限。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLimits {
    /// 道具呼び出し（＝応答の生成）の最大回数。
    pub max_steps: u32,
    /// 1 回の応答の最大トークン数。
    pub max_tokens_per_step: u32,
    /// 全体の制限時間。
    pub timeout: Duration,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self { max_steps: 40, max_tokens_per_step: 512, timeout: Duration::from_secs(10 * 60) }
    }
}

/// 進捗の通知。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AgentEvent {
    /// 道具を呼んで成功した。`summary` は結果の短い英語の説明。
    Step { n: u32, tool: String, summary: String },
    /// 応答や道具がエラーになった（次のステップでモデルに直させる）。
    Retry { n: u32, error: String },
    /// 終了した。`reason` は [`DONE_FINISHED`] などの定数。
    Done { reason: String },
}

/// モデルが `finish` を呼んで終えた。
pub const DONE_FINISHED: &str = "finished";
/// ステップ上限に達した。
pub const DONE_MAX_STEPS: &str = "maxSteps";
/// 制限時間を過ぎた。
pub const DONE_TIMEOUT: &str = "timeout";
/// 同じエラーが続けて起きた。
pub const DONE_REPEATED_ERROR: &str = "repeatedError";
/// 会話がコンテキストに収まらず、もう省略できるものが無い。
pub const DONE_CONTEXT_FULL: &str = "contextFull";

/// 道具の結果の本文の上限（文字数）。
pub const MAX_RESULT_CHARS: usize = 4_000;
/// 同じエラーがこの回数続いたら打ち切る。
const MAX_SAME_ERRORS: u32 = 3;
/// 圧縮しても残す直近の往復（アシスタントの呼び出し + 道具の結果）の数。
const KEEP_RECENT_EXCHANGES: usize = 6;
/// 省略した道具結果の本文。
const OMITTED: &str = "(省略)";
/// エンジンのエラーで応答が得られなかった時に、役割の交互を保つため代わりに入れるアシスタントの本文。
const NO_VALID_CALL: &str = "(no valid call)";
/// 応答が上限トークン数で途中切れになった時の直し方（モデル向け）。
const CUT_OFF_HINT: &str =
    "Your call was too long; split it into several smaller calls (e.g. assign at most 20 names per call).";
/// 1 メッセージあたりのテンプレートの飾り（役割名・区切りトークン）の見積もりトークン数。
const MESSAGE_OVERHEAD_TOKENS: u32 = 8;

/// 道具呼び出しループを回して `session` に整理案を組み立てる。
pub fn run_agent(
    engine: &mut dyn ChatEngine,
    session: &mut PlanSession,
    request: &str,
    limits: &AgentLimits,
    cancel: &AtomicBool,
    on_event: &dyn Fn(AgentEvent),
) -> Result<(), String> {
    let lang = prompt_lang(request);
    let tools = agent_tools();
    let grammar = tool_call_grammar(&tools);
    // 制限時間が表せないほど長ければ実質無制限。
    let deadline = Instant::now().checked_add(limits.timeout);
    let timed_out = || deadline.is_some_and(|d| Instant::now() >= d);
    let done = |reason: &str| {
        on_event(AgentEvent::Done { reason: reason.to_string() });
        Ok(())
    };

    let mut convo = Conversation::default();
    convo.push(engine, "system", system_prompt(lang));
    convo.push(engine, "user", request_message(lang, request));
    let mut last_error: Option<String> = None;
    let mut same_errors = 0;

    for n in 1..=limits.max_steps {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        if timed_out() {
            return done(DONE_TIMEOUT);
        }
        convo.compact_if_needed(engine, limits.max_tokens_per_step);

        let reply = complete_until(engine, &convo.messages, &grammar, limits.max_tokens_per_step, cancel, deadline);
        let outcome = match reply {
            Err(e) if e == CANCELLED => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.to_string());
                }
                // 中断したのは制限時間の見張り
                return done(DONE_TIMEOUT);
            }
            Err(e) if e.starts_with(ERR_CONTEXT_FULL) => {
                // 見積もりより実際のプロンプトが長かった。まだ省略できればして続け、無理なら終える。
                if !convo.compact_all_but_newest(engine) {
                    return done(DONE_CONTEXT_FULL);
                }
                Err(e)
            }
            Err(e) => {
                // 同じ会話でやり直すと同じ結果になるので、直し方を伝えてから次へ進む（追記だけ）。
                let feedback = if e.starts_with(ERR_REPLY_CUT_OFF) {
                    format!(
                        "Error: your reply did not fit in {} tokens. {CUT_OFF_HINT}",
                        limits.max_tokens_per_step
                    )
                } else {
                    format!("Error: {e}. Try a different, simpler call.")
                };
                convo.push(engine, "assistant", NO_VALID_CALL.to_string());
                convo.push(engine, "user", tool_response(&truncate_result(&feedback, MAX_RESULT_CHARS)));
                Err(e)
            }
            Ok(text) => {
                let call = parse_tool_call(&text, &tools);
                convo.push(engine, "assistant", text);
                let outcome = match call {
                    Ok((tool, _)) if tool == FINISH_TOOL => return done(DONE_FINISHED),
                    Ok((tool, args)) => match call_organize_tool(session, &tool, args.clone()) {
                        Ok(result) => {
                            let summary = step_summary(&tool, &args, &result);
                            Ok((tool, summary, fit_result(result, MAX_RESULT_CHARS)))
                        }
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(e),
                };
                let body = match &outcome {
                    Ok((_, _, body)) => body.clone(),
                    Err(e) => truncate_result(&format!("Error: {e}"), MAX_RESULT_CHARS),
                };
                convo.push(engine, "user", tool_response(&body));
                outcome.map(|(tool, summary, _)| (tool, summary))
            }
        };

        match outcome {
            Ok((tool, summary)) => {
                last_error = None;
                same_errors = 0;
                on_event(AgentEvent::Step { n, tool, summary });
            }
            Err(error) => {
                if last_error.as_deref() == Some(error.as_str()) {
                    same_errors += 1;
                } else {
                    same_errors = 1;
                    last_error = Some(error.clone());
                }
                on_event(AgentEvent::Retry { n, error });
                if same_errors >= MAX_SAME_ERRORS {
                    return done(DONE_REPEATED_ERROR);
                }
            }
        }
    }
    done(DONE_MAX_STEPS)
}

/// モデルが呼べる道具（整理用の道具 + finish）。
fn agent_tools() -> Vec<&'static str> {
    ORGANIZE_TOOLS.iter().copied().chain([FINISH_TOOL]).collect()
}

/// `complete` を呼ぶ。呼び出し中に `cancel` が立つか制限時間を過ぎたら、エンジンに中断を伝える
/// （その場合エンジンは Err("cancelled") を返し、どちらだったかは呼び出し側が見分ける）。
fn complete_until(
    engine: &mut dyn ChatEngine,
    messages: &[ChatMessage],
    grammar: &str,
    max_tokens: u32,
    cancel: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<String, String> {
    let stop = AtomicBool::new(false);
    let (finished, wait) = std::sync::mpsc::channel::<()>();
    let watched = &stop;
    std::thread::scope(|scope| {
        scope.spawn(move || loop {
            if cancel.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
                watched.store(true, Ordering::Relaxed);
                return;
            }
            // 応答が返れば（送信側が閉じれば）すぐ抜ける。
            match wait.recv_timeout(Duration::from_millis(20)) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                _ => return,
            }
        });
        let reply = engine.complete(messages, Some(grammar), max_tokens, &stop);
        drop(finished);
        reply
    })
}

/// 応答を `(道具名, 引数)` に読む。道具名が一覧に無い・形が違うときは英語のエラー文（モデルに返す）。
fn parse_tool_call(text: &str, tools: &[&str]) -> Result<(String, Value), String> {
    const SHAPE: &str = r#"expected {"tool": "<name>", "args": {...}}"#;
    let value: Value =
        serde_json::from_str(text.trim()).map_err(|e| format!("invalid tool call ({SHAPE}): {e}"))?;
    let tool = value
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("invalid tool call ({SHAPE}): \"tool\" is missing"))?;
    if !tools.contains(&tool) {
        return Err(format!("unknown tool: {tool}. Use one of: {}", tools.join(", ")));
    }
    let args = match value.get("args") {
        None | Some(Value::Null) => Value::Object(Default::default()),
        Some(args @ Value::Object(_)) => args.clone(),
        Some(_) => return Err(format!("invalid tool call ({SHAPE}): \"args\" must be an object")),
    };
    Ok((tool.to_string(), args))
}

/// 道具の結果を会話に戻す形にする（Qwen 系のテンプレートが道具の結果と見分ける印で包む）。
fn tool_response(body: &str) -> String {
    format!("{TOOL_RESPONSE_OPEN}\n{body}\n{TOOL_RESPONSE_CLOSE}")
}

/// 道具の結果を `max_chars` 以内の JSON 文字列にする。一覧（`items` 配列と `offset` を持つもの）は
/// 行の途中で切らず、収まるまで末尾の行を落として `shown`（返した行数）と `nextOffset`（続きの offset）を付ける。
/// それ以外（や 1 行も収まらない一覧）は文字数で切り詰める。
fn fit_result(result: Value, max_chars: usize) -> String {
    let to_string = |v: &Value| serde_json::to_string(v).unwrap_or_else(|e| e.to_string());
    let body = to_string(&result);
    if body.chars().count() <= max_chars {
        return body;
    }
    let (Value::Object(mut obj), true) = (result.clone(), result["items"].is_array() && result["offset"].is_u64())
    else {
        return truncate_result(&body, max_chars);
    };
    let offset = result["offset"].as_u64().unwrap_or(0);
    let Some(Value::Array(items)) = obj.remove("items") else { unreachable!("items is an array") };
    // 収まる最大の行数を二分探索する（行数が増えるほど長くなる）
    let page = |n: usize| {
        let mut o = obj.clone();
        o.insert("items".into(), Value::Array(items[..n].to_vec()));
        o.insert("shown".into(), Value::from(n));
        o.insert("nextOffset".into(), Value::from(offset + n as u64));
        to_string(&Value::Object(o))
    };
    let (mut lo, mut hi) = (0usize, items.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if page(mid).chars().count() <= max_chars {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return truncate_result(&body, max_chars);
    }
    page(lo)
}

/// 文字数で切り詰める。切ったら末尾に印を付ける（印を含めて `max_chars` 以内）。
fn truncate_result(text: &str, max_chars: usize) -> String {
    const MARK: &str = "…(truncated)";
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(MARK.chars().count());
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(MARK);
    out
}

/// 進捗表示用の結果の短い説明（英語）。
fn step_summary(tool: &str, args: &Value, result: &Value) -> String {
    let num = |key: &str| result[key].as_u64().unwrap_or(0);
    let dest = || match args["dest"].as_str() {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => "(stay)".to_string(),
    };
    match tool {
        "summarize" => format!("{} files", num("fileCount")),
        "list_files" => {
            format!("{} of {} files", result["items"].as_array().map_or(0, Vec::len), num("total"))
        }
        "add_rule" => format!("{}: {} files → {}", result["ruleId"].as_str().unwrap_or("?"), num("matched"), dest()),
        "assign" => format!("{} files → {}", num("assigned"), dest()),
        "remove_rule" => format!("{} removed: {}", args["ruleId"].as_str().unwrap_or("?"), result["removed"]),
        "unassign" => format!("{} files unassigned", num("unassigned")),
        "preview" => format!("{} operations, {} unassigned", num("opCount"), num("unassigned")),
        _ => truncate_result(&result.to_string(), 100),
    }
}

/// 会話と、各メッセージの見積もりトークン数（テンプレートの飾りを含む）。
#[derive(Default)]
struct Conversation {
    messages: Vec<ChatMessage>,
    tokens: Vec<u32>,
}

impl Conversation {
    fn push(&mut self, engine: &dyn ChatEngine, role: &str, content: String) {
        self.tokens.push(engine.count_tokens(&content) + MESSAGE_OVERHEAD_TOKENS);
        self.messages.push(ChatMessage { role: role.to_string(), content });
    }

    fn total(&self) -> u32 {
        self.tokens.iter().sum()
    }

    fn set(&mut self, engine: &dyn ChatEngine, index: usize, content: String) {
        self.tokens[index] = engine.count_tokens(&content) + MESSAGE_OVERHEAD_TOKENS;
        self.messages[index].content = content;
    }

    /// 道具結果（先頭 2 件の system・依頼文より後ろの user メッセージ）の位置。
    fn results(&self) -> Vec<usize> {
        (2..self.messages.len()).filter(|&i| self.messages[i].role == "user").collect()
    }

    /// `result` の位置の道具結果と、その直前のアシスタントの呼び出しを省略する。変えたら true。
    fn omit_exchange(&mut self, engine: &dyn ChatEngine, result: usize) -> bool {
        let mut changed = false;
        let omitted = tool_response(OMITTED);
        if self.messages[result].content != omitted {
            self.set(engine, result, omitted);
            changed = true;
        }
        if result > 2 && self.messages[result - 1].role == "assistant" {
            if let Some(call) = omit_call_args(&self.messages[result - 1].content) {
                self.set(engine, result - 1, call);
                changed = true;
            }
        }
        changed
    }

    /// 会話がコンテキスト長の 75% を超えていたら、古い往復をまとめて省略する。
    /// コンテキストが小さいモデルでは、応答の分（`max_tokens`）と見積もり誤差の余裕（10%）を
    /// 残せる長さの方が短ければそちらを上限にする。
    ///
    /// 省略するたびに KV キャッシュはその位置から作り直しになる（ハイブリッド型では全部）ので、
    /// 少しずつではなく一度に大きく削る: まず直近 6 往復より前をすべて省略し、それでも上限を
    /// 超えるときだけ直近の往復も古い順に（最新の 1 往復は残して）コンテキストの半分まで省略する。
    fn compact_if_needed(&mut self, engine: &dyn ChatEngine, max_tokens: u32) {
        let context = engine.context_len();
        let limit = (context / 4 * 3).min(context.saturating_sub(max_tokens + context / 10));
        if self.total() <= limit {
            return;
        }
        let results = self.results();
        let recent_from = results.len().saturating_sub(KEEP_RECENT_EXCHANGES);
        for &i in &results[..recent_from] {
            self.omit_exchange(engine, i);
        }
        if self.total() <= limit {
            return;
        }
        let target = context / 2;
        let newest = results.last().copied();
        for &i in &results[recent_from..] {
            if self.total() <= target || Some(i) == newest {
                break;
            }
            self.omit_exchange(engine, i);
        }
    }

    /// 最新の 1 往復を除くすべての往復を省略する（実際のプロンプトが収まらなかった時用）。変えたら true。
    fn compact_all_but_newest(&mut self, engine: &dyn ChatEngine) -> bool {
        let results = self.results();
        let keep = results.len().saturating_sub(1);
        let mut changed = false;
        for &i in &results[..keep] {
            changed |= self.omit_exchange(engine, i);
        }
        changed
    }
}

/// アシスタントの呼び出しの引数を省略した形を返す（道具名は残す）。短くならなければ None。
fn omit_call_args(call: &str) -> Option<String> {
    let omitted = match serde_json::from_str::<Value>(call) {
        Ok(value) => match (value.get("tool").and_then(Value::as_str), value.get("args")) {
            (Some(_), Some(Value::Object(args))) if args.is_empty() => return None,
            (Some(tool), _) => format!(r#"{{"tool": {}, "args": "{OMITTED}"}}"#, Value::from(tool)),
            (None, _) => OMITTED.to_string(),
        },
        Err(_) => OMITTED.to_string(),
    };
    (omitted.chars().count() < call.chars().count()).then_some(omitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_llm::engine::FakeEngine;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str, files: &[&str]) -> Self {
            let p = std::env::temp_dir().join(format!("shirube-llm-agent-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            for f in files {
                std::fs::write(p.join(f), b"x").unwrap();
            }
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const FILES: &[&str] = &["a.jpg", "b.jpg", "写真メモ.txt"];
    const SUMMARIZE: &str = r#"{"tool": "summarize", "args": {}}"#;
    const FINISH: &str = r#"{"tool": "finish", "args": {}}"#;

    fn open(dir: &Path) -> PlanSession {
        PlanSession::open(dir).unwrap()
    }

    /// run_agent を回して (結果, イベント列) を返す。
    fn run(
        engine: &mut FakeEngine,
        session: &mut PlanSession,
        limits: &AgentLimits,
        cancel: &AtomicBool,
    ) -> (Result<(), String>, Vec<AgentEvent>) {
        let events = RefCell::new(Vec::new());
        let result = run_agent(engine, session, "画像をまとめて", limits, cancel, &|e| events.borrow_mut().push(e));
        (result, events.into_inner())
    }

    fn done(events: &[AgentEvent]) -> &str {
        match events.last() {
            Some(AgentEvent::Done { reason }) => reason,
            other => panic!("last event is not Done: {other:?}"),
        }
    }

    fn folders(session: &PlanSession) -> Vec<(String, usize)> {
        session.preview().folders
    }

    #[test]
    fn default_limits_match_the_spec() {
        let l = AgentLimits::default();
        assert_eq!((l.max_steps, l.max_tokens_per_step, l.timeout), (40, 512, Duration::from_secs(600)));
    }

    #[test]
    fn summarize_add_rule_finish_builds_the_plan() {
        let t = TempDir::new("happy", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([
            SUMMARIZE,
            r#"{"tool": "add_rule", "args": {"extensions": ["jpg"], "dest": "画像"}}"#,
            FINISH,
        ]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(folders(&s), vec![("画像".to_string(), 2)]);
        assert_eq!(done(&events), DONE_FINISHED);
        let steps: Vec<(u32, &str)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Step { n, tool, .. } => Some((*n, tool.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(steps, vec![(1, "summarize"), (2, "add_rule")]);
        assert!(matches!(&events[1], AgentEvent::Step { summary, .. } if summary.contains("画像")), "{events:?}");

        // 文法つきで呼び、会話は system → 依頼 → (呼び出し → 結果)* の順に伸びる
        assert_eq!(engine.calls.len(), 3);
        let grammar = engine.calls[0].1.as_deref().unwrap();
        assert!(grammar.contains(r#""\"finish\"""#) && grammar.contains(r#""\"add_rule\"""#), "{grammar}");
        let last = &engine.calls[2].0;
        let roles: Vec<&str> = last.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user", "assistant", "user"]);
        assert_eq!(last[0].content, system_prompt("ja"));
        assert!(last[1].content.contains("画像をまとめて"));
        assert_eq!(last[2].content, SUMMARIZE);
        assert!(last[3].content.starts_with("<tool_response>\n{") && last[3].content.ends_with("}\n</tool_response>"));
        assert!(last[3].content.contains("\"fileCount\":3"), "{}", last[3].content);
    }

    #[test]
    fn conversation_is_append_only() {
        let t = TempDir::new("append", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([SUMMARIZE, r#"{"tool": "nope", "args": {}}"#, SUMMARIZE, FINISH]);
        let (result, _) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        for pair in engine.calls.windows(2) {
            let (before, after) = (&pair[0].0, &pair[1].0);
            assert_eq!(&after[..before.len()], &before[..], "earlier messages must not change");
            assert_eq!(after.len(), before.len() + 2);
        }
    }

    #[test]
    fn invalid_tool_name_returns_an_error_and_the_model_can_fix_it() {
        let t = TempDir::new("badtool", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([
            r#"{"tool": "add_rules", "args": {"extensions": ["jpg"], "dest": "Images"}}"#,
            r#"{"tool": "add_rule", "args": {"extensions": ["jpg"], "dest": "Images"}}"#,
            FINISH,
        ]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert!(
            matches!(&events[0], AgentEvent::Retry { n: 1, error } if error.contains("unknown tool: add_rules")),
            "{events:?}"
        );
        let second = &engine.calls[1].0;
        let feedback = &second.last().unwrap().content;
        assert!(feedback.starts_with("<tool_response>\nError: unknown tool: add_rules"), "{feedback}");
        assert!(feedback.contains("add_rule"), "the error lists the valid tools: {feedback}");
        assert_eq!(folders(&s), vec![("Images".to_string(), 2)]);
        assert_eq!(done(&events), DONE_FINISHED);
    }

    #[test]
    fn malformed_json_and_invalid_arguments_are_reported_back() {
        let t = TempDir::new("badjson", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([
            "not json",
            r#"{"args": {}}"#,
            r#"{"tool": "assign", "args": {"names": ["a.jpg"], "bogus": 1}}"#,
            FINISH,
        ]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        let errors: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Retry { error, .. } => Some(error.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 3, "{events:?}");
        assert!(errors[0].starts_with("invalid tool call"), "{}", errors[0]);
        assert!(errors[1].starts_with("invalid tool call"), "{}", errors[1]);
        assert!(errors[2].contains("unknown field"), "{}", errors[2]);
        assert_eq!(done(&events), DONE_FINISHED);
    }

    #[test]
    fn three_identical_errors_in_a_row_stop_the_agent() {
        let t = TempDir::new("repeat", FILES);
        let mut s = open(&t.0);
        let bad = r#"{"tool": "assign", "args": {"names": ["missing.txt"], "dest": "X"}}"#;
        let mut engine = FakeEngine::new([bad, bad, bad, FINISH]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(engine.calls.len(), 3);
        assert_eq!(events.iter().filter(|e| matches!(e, AgentEvent::Retry { .. })).count(), 3);
        assert_eq!(done(&events), DONE_REPEATED_ERROR);
    }

    #[test]
    fn a_success_between_errors_resets_the_error_count() {
        let t = TempDir::new("reset", FILES);
        let mut s = open(&t.0);
        let bad = r#"{"tool": "assign", "args": {"names": ["missing.txt"], "dest": "X"}}"#;
        let mut engine = FakeEngine::new([bad, bad, SUMMARIZE, bad, bad, FINISH]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_FINISHED);
    }

    fn cut_off() -> Result<String, String> {
        Err(format!("{ERR_REPLY_CUT_OFF}（512 トークン）"))
    }

    #[test]
    fn engine_errors_add_actionable_feedback_and_keep_roles_alternating() {
        let t = TempDir::new("engine-err", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::with_results([cut_off(), Ok(SUMMARIZE.to_string()), Ok(FINISH.to_string())]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert!(matches!(&events[0], AgentEvent::Retry { n: 1, error } if error.starts_with(ERR_REPLY_CUT_OFF)));
        assert_eq!(done(&events), DONE_FINISHED);
        // 同じ会話でやり直さず、代わりのアシスタント文と直し方つきのエラーを追記する
        let second = &engine.calls[1].0;
        assert_eq!(second.len(), engine.calls[0].0.len() + 2);
        assert!(second.starts_with(&engine.calls[0].0));
        assert_eq!(second[2], ChatMessage::new("assistant", NO_VALID_CALL));
        assert_eq!(
            second[3].content,
            format!("<tool_response>\nError: your reply did not fit in 512 tokens. {CUT_OFF_HINT}\n</tool_response>")
        );
        assert!(CUT_OFF_HINT.contains("assign at most 20 names per call"));
        let roles: Vec<&str> = engine.calls[2].0.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user", "assistant", "user"]);

        // その他のエンジンのエラーも本文つきで返す
        let mut s = open(&t.0);
        let mut engine = FakeEngine::with_results([Err("boom".to_string()), Ok(FINISH.to_string())]);
        let (result, _) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert!(engine.calls[1].0[3].content.contains("Error: boom. Try a different, simpler call."));
    }

    #[test]
    fn repeated_identical_engine_errors_stop_the_agent() {
        let t = TempDir::new("engine-repeat", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::with_results([cut_off(), cut_off(), cut_off(), Ok(FINISH.to_string())]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(engine.calls.len(), 3);
        assert_eq!(done(&events), DONE_REPEATED_ERROR);
    }

    #[test]
    fn placeholder_turns_render_with_every_chat_template() {
        use super::super::template::JinjaTemplate;
        let messages = [
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "request"),
            ChatMessage::new("assistant", NO_VALID_CALL),
            ChatMessage::new("user", &tool_response(&format!("Error: x. {CUT_OFF_HINT}"))),
            ChatMessage::new("assistant", r#"{"tool": "assign", "args": "(省略)"}"#),
            ChatMessage::new("user", &tool_response(OMITTED)),
        ];
        for source in [
            include_str!("testdata/qwen3.6-35b-a3b.jinja"),
            include_str!("testdata/gpt-oss-20b.jinja"),
            include_str!("testdata/gemma-4-26b-a4b-it.jinja"),
        ] {
            let rendered = JinjaTemplate::new(source).unwrap().render(&messages, "", "", &[]).unwrap();
            assert!(rendered.contains(NO_VALID_CALL) && rendered.contains(CUT_OFF_HINT), "{rendered}");
        }
    }

    #[test]
    fn context_full_with_nothing_left_to_omit_ends_immediately() {
        let t = TempDir::new("ctx-full", FILES);
        let mut s = open(&t.0);
        let full = || Err(format!("{ERR_CONTEXT_FULL}（プロンプト 9000 + 応答上限 512 トークン > コンテキスト長 8192）"));
        let mut engine = FakeEngine::with_results([full(), Ok(FINISH.to_string())]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(engine.calls.len(), 1);
        assert_eq!(events, vec![AgentEvent::Done { reason: DONE_CONTEXT_FULL.to_string() }]);

        // まだ省略できる往復があれば省略して続ける
        let mut s = open(&t.0);
        let mut engine =
            FakeEngine::with_results([Ok(SUMMARIZE.to_string()), Ok(SUMMARIZE.to_string()), full(), full(), Ok(FINISH.to_string())]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(engine.calls.len(), 4);
        assert_eq!(engine.calls[3].0[3].content, tool_response(OMITTED));
        assert_ne!(engine.calls[3].0[5].content, tool_response(OMITTED), "the newest result is kept");
        assert_eq!(done(&events), DONE_CONTEXT_FULL);
    }

    #[test]
    fn stops_at_the_step_limit() {
        let t = TempDir::new("steps", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new(vec![SUMMARIZE; 41]);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(engine.calls.len(), 40);
        assert_eq!(events.iter().filter(|e| matches!(e, AgentEvent::Step { .. })).count(), 40);
        assert_eq!(done(&events), DONE_MAX_STEPS);
    }

    #[test]
    fn cancel_returns_cancelled() {
        let t = TempDir::new("cancel", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([SUMMARIZE, SUMMARIZE, SUMMARIZE, FINISH]);
        let cancel = AtomicBool::new(false);
        let events = RefCell::new(Vec::new());
        // 1 ステップ目の通知の中でキャンセルする
        let result = run_agent(&mut engine, &mut s, "", &AgentLimits::default(), &cancel, &|e| {
            cancel.store(true, Ordering::Relaxed);
            events.borrow_mut().push(e);
        });
        assert_eq!(result, Err(CANCELLED.to_string()));
        assert!(engine.calls.len() <= 2, "{}", engine.calls.len());
        assert!(!events.borrow().iter().any(|e| matches!(e, AgentEvent::Done { .. })));

        // 最初から立っていれば何も呼ばずに終わる
        let mut engine = FakeEngine::new([FINISH]);
        let (result, _) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(true));
        assert_eq!(result, Err(CANCELLED.to_string()));
    }

    #[test]
    fn timeout_stops_the_agent() {
        let t = TempDir::new("timeout", FILES);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([SUMMARIZE, FINISH]);
        let limits = AgentLimits { timeout: Duration::ZERO, ..AgentLimits::default() };
        let (result, events) = run(&mut engine, &mut s, &limits, &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_TIMEOUT);
        assert!(engine.calls.is_empty());
    }

    #[test]
    fn tool_results_are_truncated() {
        assert_eq!(truncate_result("abc", 10), "abc");
        let long = "あ".repeat(MAX_RESULT_CHARS + 10);
        let cut = truncate_result(&long, MAX_RESULT_CHARS);
        assert!(cut.chars().count() <= MAX_RESULT_CHARS, "{}", cut.chars().count());
        assert!(cut.ends_with("…(truncated)"), "{cut}");

        // 長い一覧を返す道具の結果も切り詰めて会話に入る
        let names: Vec<String> = (0..80).map(|i| format!("long-file-name-{i:03}-{}.txt", "x".repeat(40))).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("truncate", &refs);
        let mut s = open(&t.0);
        let mut engine = FakeEngine::new([r#"{"tool": "list_files", "args": {"limit": 500}}"#, FINISH]);
        let (result, _) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        let content = &engine.calls[1].0.last().unwrap().content;
        let body = content.strip_prefix("<tool_response>\n").unwrap().strip_suffix("\n</tool_response>").unwrap();
        // 一覧は行の途中で切らず、収まる行数に減らして続きの位置を付ける
        assert!(body.chars().count() <= MAX_RESULT_CHARS, "{}", body.chars().count());
        let page: Value = serde_json::from_str(body).expect("list_files result stays valid JSON");
        let shown = page["shown"].as_u64().unwrap() as usize;
        assert!(shown > 0 && shown < 80, "{shown}");
        assert_eq!(page["items"].as_array().unwrap().len(), shown);
        assert_eq!(page["nextOffset"].as_u64().unwrap() as usize, shown);
        assert_eq!(page["total"], 80);
        assert_eq!(page["items"][0]["name"], names[0]);
    }

    #[test]
    fn fit_result_trims_whole_rows_and_keeps_other_results_truncated() {
        let rows: Vec<Value> = (0..50).map(|i| serde_json::json!({"name": format!("{i:02}-{}", "x".repeat(30))})).collect();
        let list = serde_json::json!({"total": 120, "offset": 20, "items": rows});
        let fitted: Value = serde_json::from_str(&fit_result(list.clone(), 500)).unwrap();
        let shown = fitted["shown"].as_u64().unwrap();
        assert!(shown > 0 && shown < 50);
        assert_eq!(fitted["nextOffset"], 20 + shown);
        assert_eq!(fitted["offset"], 20);
        assert!(serde_json::to_string(&fitted).unwrap().chars().count() <= 500);
        // 1 行多ければ収まらない（最大まで詰めている）
        let mut more = fitted.clone();
        more["items"] = Value::Array(list["items"].as_array().unwrap()[..shown as usize + 1].to_vec());
        assert!(serde_json::to_string(&more).unwrap().chars().count() > 500);
        // 収まるならそのまま（shown は付けない）
        assert_eq!(fit_result(list.clone(), 100_000), serde_json::to_string(&list).unwrap());
        // 一覧以外は文字数で切る
        let other = serde_json::json!({"text": "y".repeat(1000)});
        assert!(fit_result(other, 100).ends_with("…(truncated)"));
    }

    #[test]
    fn long_conversations_are_compacted_in_one_go_keeping_recent_exchanges() {
        // 12 ファイル → list_files の結果は 1 回あたり約 1,100 文字（≒ 400 トークン）。
        let names: Vec<String> = (0..12).map(|i| format!("document-{i:02}-quarterly-report.pdf")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("compact", &refs);
        let mut s = open(&t.0);
        let list = r#"{"tool": "list_files", "args": {}}"#;
        let mut responses = vec![list; 20];
        responses.push(FINISH);
        let mut engine = FakeEngine::new(responses).with_context_len(8192);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_FINISHED);

        let limit = 8192 * 3 / 4;
        let mut compactions = 0;
        for (i, (messages, _)) in engine.calls.iter().enumerate() {
            let total: u32 = messages.iter().map(|m| estimate(&m.content)).sum();
            assert!(total <= limit, "call {i}: {total} tokens > {limit}");
            if i > 0 && !messages.starts_with(&engine.calls[i - 1].0) {
                compactions += 1;
            }
            // system と依頼文はそのまま、直近 6 往復の結果は省略しない
            assert_eq!(messages[0].content, system_prompt("ja"));
            assert!(messages[1].content.contains("画像をまとめて"));
            let results: Vec<&ChatMessage> = messages[2..].iter().filter(|m| m.role == "user").collect();
            for m in results.iter().rev().take(KEEP_RECENT_EXCHANGES) {
                assert!(!m.content.contains(OMITTED), "call {i}: a recent result was omitted");
            }
        }
        // 圧縮は毎ターンではなく、まれに一度にまとめて行う
        assert!((1..=4).contains(&compactions), "{compactions} compactions");
        let last = &engine.calls.last().unwrap().0;
        let omitted = last.iter().filter(|m| m.content == format!("{TOOL_RESPONSE_OPEN}\n{OMITTED}\n{TOOL_RESPONSE_CLOSE}")).count();
        assert!(omitted >= 4, "{omitted} omitted");
        // アシスタントの呼び出しは省略しない
        assert!(last.iter().filter(|m| m.role == "assistant").all(|m| m.content == list));
    }

    #[test]
    fn compaction_omits_recent_results_only_when_still_too_long() {
        // コンテキストが小さく、直近 6 往復でも収まらない場合は古い順に省略して収める（最新の結果は残す）。
        let names: Vec<String> = (0..30).map(|i| format!("document-{i:02}-quarterly-report.pdf")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("compact-small", &refs);
        let mut s = open(&t.0);
        let list = r#"{"tool": "list_files", "args": {}}"#;
        let mut responses = vec![list; 10];
        responses.push(FINISH);
        let mut engine = FakeEngine::new(responses).with_context_len(4096);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_FINISHED);
        for (i, (messages, _)) in engine.calls.iter().enumerate() {
            let total: u32 = messages.iter().map(|m| estimate(&m.content)).sum();
            assert!(total <= 4096 * 3 / 4, "call {i}: {total}");
            if messages.len() > 2 {
                assert!(!messages.last().unwrap().content.contains(OMITTED), "call {i}: newest result omitted");
            }
        }
    }

    #[test]
    fn compaction_leaves_room_for_the_reply_on_small_contexts() {
        // コンテキスト 3,072 では 75%（2,304）+ 応答 512 で誤差の余裕が無いので、応答と誤差（10%）の分を
        // 残せる 2,253 を上限に圧縮する。
        let names: Vec<String> = (0..12).map(|i| format!("document-{i:02}-quarterly-report.pdf")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("compact-room", &refs);
        let mut s = open(&t.0);
        let list = r#"{"tool": "list_files", "args": {}}"#;
        let mut responses = vec![list; 8];
        responses.push(FINISH);
        let mut engine = FakeEngine::new(responses).with_context_len(3072);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_FINISHED);
        let mut compacted = false;
        for (i, (messages, _)) in engine.calls.iter().enumerate() {
            let total: u32 = messages.iter().map(|m| estimate(&m.content)).sum();
            assert!(total + 512 + 307 <= 3072, "call {i}: {total}");
            compacted |= messages.iter().any(|m| m.content.contains(OMITTED));
        }
        assert!(compacted);
    }

    #[test]
    fn compaction_also_omits_old_call_arguments_keeping_the_tool_name() {
        let names: Vec<String> = (0..40).map(|i| format!("photo-{i:02}-from-the-summer-holiday.jpg")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("compact-calls", &refs);
        let mut s = open(&t.0);
        // 大きな assign を繰り返す（結果は短いが呼び出しが長い）
        let assign = serde_json::json!({ "tool": "assign", "args": { "names": names, "dest": "Photos" } }).to_string();
        let mut responses = vec![assign.clone(); 12];
        responses.push(FINISH.to_string());
        let mut engine = FakeEngine::new(responses).with_context_len(8192);
        let (result, events) = run(&mut engine, &mut s, &AgentLimits::default(), &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(done(&events), DONE_FINISHED);
        let last = &engine.calls.last().unwrap().0;
        let calls: Vec<&str> = last.iter().filter(|m| m.role == "assistant").map(|m| m.content.as_str()).collect();
        assert!(calls.contains(&r#"{"tool": "assign", "args": "(省略)"}"#), "{calls:?}");
        // 直近 6 往復の呼び出しはそのまま
        assert!(calls.iter().rev().take(KEEP_RECENT_EXCHANGES).all(|c| *c == assign));
        for (i, (messages, _)) in engine.calls.iter().enumerate() {
            let total: u32 = messages.iter().map(|m| estimate(&m.content)).sum();
            assert!(total <= 8192 * 3 / 4, "call {i}: {total}");
        }
    }

    #[test]
    fn omit_call_args_only_shortens() {
        assert_eq!(omit_call_args(SUMMARIZE), None);
        assert_eq!(
            omit_call_args(r#"{"tool": "assign", "args": {"names": ["a.jpg", "b.jpg"], "dest": "Images"}}"#).as_deref(),
            Some(r#"{"tool": "assign", "args": "(省略)"}"#)
        );
        assert_eq!(omit_call_args("{}"), None);
        assert_eq!(omit_call_args(&"x".repeat(50)).as_deref(), Some(OMITTED));
    }

    /// stop フラグが立つまで生成を続けるふりをするエンジン（中断経路のテスト用）。
    struct BlockingEngine;
    impl ChatEngine for BlockingEngine {
        fn complete(&mut self, _: &[ChatMessage], _: Option<&str>, _: u32, stop: &AtomicBool) -> Result<String, String> {
            let started = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                assert!(started.elapsed() < Duration::from_secs(10), "stop flag was never set");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(CANCELLED.to_string())
        }
        fn context_len(&self) -> u32 {
            8192
        }
    }

    #[test]
    fn cancel_during_generation_interrupts_the_engine() {
        let t = TempDir::new("cancel-gen", FILES);
        let mut s = open(&t.0);
        let cancel = AtomicBool::new(false);
        let events = RefCell::new(Vec::new());
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            run_agent(&mut BlockingEngine, &mut s, "", &AgentLimits::default(), &cancel, &|e| {
                events.borrow_mut().push(e)
            })
        });
        assert_eq!(result, Err(CANCELLED.to_string()));
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn timeout_during_generation_interrupts_the_engine() {
        let t = TempDir::new("timeout-gen", FILES);
        let mut s = open(&t.0);
        let limits = AgentLimits { timeout: Duration::from_millis(100), ..AgentLimits::default() };
        let events = RefCell::new(Vec::new());
        let started = Instant::now();
        let result =
            run_agent(&mut BlockingEngine, &mut s, "", &limits, &AtomicBool::new(false), &|e| events.borrow_mut().push(e));
        assert_eq!(result, Ok(()));
        assert_eq!(events.into_inner(), vec![AgentEvent::Done { reason: DONE_TIMEOUT.to_string() }]);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    fn estimate(text: &str) -> u32 {
        crate::local_llm::engine::estimate_tokens(text) + MESSAGE_OVERHEAD_TOKENS
    }

    /// 実モデルでのスモークテスト。`SHIRUBE_TEST_GGUF` に GGUF を渡して
    /// `cargo test --lib -- --ignored --nocapture local_llm_agent_smoke` で実行する。
    #[test]
    #[ignore = "SHIRUBE_TEST_GGUF に GGUF のパスを渡して手動で実行する"]
    fn local_llm_agent_smoke() {
        use crate::local_llm::engine::LlamaEngine;
        let path = std::env::var("SHIRUBE_TEST_GGUF").expect("SHIRUBE_TEST_GGUF を設定してください");
        let names: Vec<String> = (0..20)
            .map(|i| match i % 4 {
                0 => format!("IMG_{i:04}.jpg"),
                1 => format!("report-{i}.pdf"),
                2 => format!("メモ{i}.txt"),
                _ => format!("song{i}.mp3"),
            })
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = TempDir::new("smoke", &refs);
        let mut s = open(&t.0);
        let mut engine = LlamaEngine::load(Path::new(&path)).unwrap();
        eprintln!("context_len={} system_prompt_tokens={}", engine.context_len(), engine.count_tokens(&system_prompt("en")));

        // 文法を llama.cpp が読み込めること（読めなければ Err になる）。
        let grammar = tool_call_grammar(&agent_tools());
        let messages = [
            ChatMessage::new("system", "Reply with a tool call."),
            ChatMessage::new("user", "Call summarize."),
        ];
        let reply = engine.complete(&messages, Some(&grammar), 128, &AtomicBool::new(false));
        eprintln!("grammar probe: {reply:?}");
        let reply = reply.unwrap();
        let parsed: Value = serde_json::from_str(&reply).unwrap();
        assert!(parsed["args"].is_object(), "{reply}");

        let started = Instant::now();
        let result = run_agent(
            &mut engine,
            &mut s,
            "sort by file type",
            &AgentLimits { timeout: Duration::from_secs(300), ..AgentLimits::default() },
            &AtomicBool::new(false),
            &|e| eprintln!("{e:?}"),
        );
        eprintln!("result={result:?} elapsed={:?}", started.elapsed());
        eprintln!("preview={}", serde_json::to_string(&s.preview()).unwrap());
        assert_eq!(result, Ok(()));
    }
}
