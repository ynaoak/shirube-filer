//! ローカル整理の実行管理。読み込んだエンジンを持ち続け（初回使用時に読み込み、5 分使わなければ
//! 解放）、整理の実行を同時に 1 件だけ受け付けてキャンセルと進捗通知を扱う。
//!
//! - フロントへ返すエラーは i18n キー（`llm.error.*`）。詳細を伴うものは `キー:詳細` の形。
//! - エンジンの読み込み・推論は呼び出し側の blocking スレッドで動く。パニックは捕まえてエラーにし、
//!   推論中のパニックではエンジンの状態を信用せず解放する。
//! - 実行中はエンジンのロックを持ち続けるので、アイドル解放は実行中のエンジンに触れない。
//! - モデルの削除・データ初期化の前は [`LlmState::with_unloaded`] でエンジンを解放し、その間の実行を
//!   受け付けない。アプリ終了時は [`LlmState::shutdown`] で中断させてから解放する（待つのは上限まで）。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::agent::{run_agent, AgentEvent, AgentLimits};
use super::catalog;
use super::engine::{ChatEngine, CANCELLED, CPU_UNSUPPORTED_PREFIX};
use crate::organize::model::{fingerprint, read_entries, PlanSource, ValidatedPlan};
use crate::organize::session::PlanSession;
use crate::organize::settings::load_ai_settings_at;
use crate::organize::validate::validate_plan;

/// 最後に使ってからこの時間が経ったエンジンを解放する。
pub const IDLE_UNLOAD: Duration = Duration::from_secs(5 * 60);
/// アイドル解放を確かめる間隔。
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// 使うモデルが選ばれていない・カタログに無い・インストールされていない。
pub const ERR_NO_MODEL: &str = "llm.error.noModel";
/// 別の整理を実行中。
pub const ERR_BUSY: &str = "llm.error.busy";
/// 対象がローカルの実在するフォルダではない（仮想パス・相対パス・存在しない・ファイル）。
pub const ERR_INVALID_FOLDER: &str = "llm.error.invalidFolder";
/// 整理を実行中のため、モデルの削除・データの初期化ができない。
pub const ERR_IN_USE: &str = "llm.error.inUse";
/// ユーザーがキャンセルした。
pub const ERR_CANCELLED: &str = "llm.error.cancelled";
/// モデルの読み込みに失敗した。後ろにエンジンのエラー文が続く。
pub const ERR_LOAD_FAILED_PREFIX: &str = "llm.error.loadFailed:";
/// CPU がローカル AI に必要な命令（AVX2 等）を持たない。後ろに足りない命令の名前が続く。
pub const ERR_CPU_UNSUPPORTED_PREFIX: &str = "llm.error.cpuUnsupported:";
/// 想定外のエラー（パニック・エージェントのエラー）。後ろに詳細が続く。
pub const ERR_INTERNAL_PREFIX: &str = "llm.error.internal:";

/// アプリ終了時に、実行中の整理の中断を待つ上限。過ぎたら解放を諦めて終了する（OS が後始末する）。
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// ローカル整理の結果。`done_reason` はエージェントが終えた理由（agent.rs の `DONE_*`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRunResult {
    pub validated: ValidatedPlan,
    pub done_reason: Option<String>,
}

/// 進捗イベント（`llm:organize-progress`）の本文。どれも `kind` を持つ camelCase の JSON。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum OrganizeProgress {
    /// エージェントを始める前の段階。
    Phase(RunPhase),
    /// エージェントの進捗（`step` / `retry` / `done`）。
    Agent(AgentEvent),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RunPhase {
    /// モデルを読み込み中（数 GB〜20GB あり時間がかかる）。
    Loading { model: String },
}

/// モデルファイルを読み込んでエンジンを作る。cancel が立てば Err(CANCELLED)。
pub type Loader<'a> = dyn Fn(&Path, &AtomicBool) -> Result<Box<dyn ChatEngine>, String> + 'a;

struct Loaded {
    model: String,
    engine: Box<dyn ChatEngine>,
    last_used: Instant,
}

#[derive(Default)]
struct Inner {
    engine: Mutex<Option<Loaded>>,
    running: AtomicBool,
    cancel: Arc<AtomicBool>,
    /// `cancel()` の「実行中なら立てる」と、実行の終わりの「下ろす」を排他にする
    /// （終わりかけの実行へのキャンセルが、終わった後に立って次の実行を止めないように）。
    cancel_lock: Mutex<()>,
    /// 実行中の整理が使うモデルの id（実行していない間は None）。
    run_model: Mutex<Option<String>>,
}

/// Tauri の managed state。複製しても同じ状態を指す。
#[derive(Clone, Default)]
pub struct LlmState {
    inner: Arc<Inner>,
}

/// 実行中フラグを下ろす（パニックで抜けても下ろす）。キャンセルフラグも先に下ろしておき、
/// 実行の開始では触らない（開始直後に来たキャンセルを開始処理で消してしまわないため）。
struct RunningGuard<'a>(&'a Inner);
impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        *self.0.run_model.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _lock = self.0.cancel_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.0.cancel.store(false, Ordering::Relaxed);
        self.0.running.store(false, Ordering::Release);
    }
}

impl LlmState {
    fn engine_slot(&self) -> MutexGuard<'_, Option<Loaded>> {
        self.inner.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_running(&self) -> bool {
        self.inner.running.load(Ordering::Acquire)
    }

    /// 読み込み済みのモデルの id。
    #[cfg(test)]
    pub fn loaded_model(&self) -> Option<String> {
        self.engine_slot().as_ref().map(|l| l.model.clone())
    }

    /// 実行中の整理を中断させる（実行していなければ何もしない）。
    pub fn cancel(&self) {
        let _lock = self.inner.cancel_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_running() {
            self.inner.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// 実行中でなければエンジンを解放し、`f` を実行し終えるまで新しい実行を受け付けない
    /// （モデルファイルの削除・データの初期化の前に使う）。実行中なら [`ERR_IN_USE`]。
    pub fn with_unloaded<R>(&self, f: impl FnOnce() -> R) -> Result<R, String> {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return Err(ERR_IN_USE.to_string());
        }
        let _running = RunningGuard(&self.inner);
        // 推論スレッドの終了は LlamaEngine の Drop が待つ
        self.engine_slot().take();
        Ok(f())
    }

    /// `id` のモデルを読み込んでいるか、実行中の整理が使っているか（使うモデルがまだ決まっていない
    /// 実行中も、安全側に true）。モデルの削除でエンジンの解放が要るかの判定に使う。
    pub fn holds_model(&self, id: &str) -> bool {
        if self.is_running() {
            // 実行中はエンジンを実行が持つ（別のモデルが残っていれば実行が解放する）
            return self.inner.run_model.lock().unwrap_or_else(|e| e.into_inner()).as_deref().is_none_or(|m| m == id);
        }
        match self.inner.engine.try_lock() {
            Ok(slot) => slot.as_ref().is_some_and(|l| l.model == id),
            // 実行の開始直後などでロック中。安全側に倒す
            Err(_) => true,
        }
    }

    /// 実行中でなければエンジンを解放する。実行中なら [`ERR_IN_USE`]。
    #[cfg(test)]
    pub fn unload(&self) -> Result<(), String> {
        self.with_unloaded(|| ())
    }

    /// アプリ終了時の後始末。実行中なら中断させ、`wait` を上限にエンジンのロックが空くのを待って解放する。
    /// 解放できたら（読み込んでいなかった場合も）true。上限を過ぎたら何もせず false（終了を止めない）。
    pub fn shutdown(&self, wait: Duration) -> bool {
        self.cancel();
        let deadline = Instant::now() + wait;
        loop {
            if let Ok(mut slot) = self.inner.engine.try_lock() {
                slot.take();
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 実行中でなく、最後の使用から [`IDLE_UNLOAD`] 経っていればエンジンを解放する。解放したら true。
    pub fn unload_if_idle(&self, now: Instant) -> bool {
        if self.is_running() {
            return false;
        }
        // 実行中はロックが取られている。待たずに次の機会にする。
        let Ok(mut slot) = self.inner.engine.try_lock() else { return false };
        let idle = slot.as_ref().is_some_and(|l| now.saturating_duration_since(l.last_used) >= IDLE_UNLOAD);
        if idle {
            *slot = None;
        }
        idle
    }

    /// アイドル解放を定期的に確かめるスレッドを起動する（アプリの存続中動き続ける）。
    pub fn spawn_idle_unloader(&self) {
        let state = self.clone();
        std::thread::Builder::new()
            .name("llm-idle-unloader".into())
            .spawn(move || loop {
                std::thread::sleep(IDLE_CHECK_INTERVAL);
                state.unload_if_idle(Instant::now());
            })
            .map(drop)
            .unwrap_or_else(|e| eprintln!("llm idle unloader: {e}"));
    }

    /// `folder` を `config_dir` の設定で選ばれたモデルで整理し、検証済みの整理案を返す。
    /// 呼んだスレッドをブロックする。
    pub fn run(
        &self,
        config_dir: &Path,
        models_dir: &Path,
        folder: &str,
        request: &str,
        loader: &Loader,
        on_progress: &dyn Fn(OrganizeProgress),
    ) -> Result<LocalRunResult, String> {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return Err(ERR_BUSY.to_string());
        }
        let _running = RunningGuard(&self.inner);
        let cancel: &AtomicBool = &self.inner.cancel;

        let root = local_folder(folder)?;
        let (model, model_path) = selected_model(config_dir, models_dir)?;
        *self.inner.run_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(model.clone());
        let mut session = PlanSession::open(&root).map_err(|_| ERR_INVALID_FOLDER.to_string())?;

        let mut slot = self.engine_slot();
        if slot.as_ref().is_some_and(|l| l.model != model) {
            // 別のモデルを読む前に解放してメモリを空ける
            *slot = None;
        }
        if slot.is_none() {
            on_progress(OrganizeProgress::Phase(RunPhase::Loading { model: model.clone() }));
            let engine = match catch_unwind(AssertUnwindSafe(|| loader(&model_path, cancel))) {
                Ok(Ok(engine)) => engine,
                Ok(Err(_)) if cancel.load(Ordering::Relaxed) => return Err(ERR_CANCELLED.to_string()),
                Ok(Err(e)) => {
                    return Err(match e.strip_prefix(CPU_UNSUPPORTED_PREFIX) {
                        Some(missing) => format!("{ERR_CPU_UNSUPPORTED_PREFIX}{missing}"),
                        None => format!("{ERR_LOAD_FAILED_PREFIX}{e}"),
                    })
                }
                Err(panic) => return Err(format!("{ERR_INTERNAL_PREFIX}{}", panic_message(&*panic))),
            };
            *slot = Some(Loaded { model: model.clone(), engine, last_used: Instant::now() });
        }
        let Some(loaded) = slot.as_mut() else { unreachable!("engine was just loaded") };

        let limits = AgentLimits::default();
        let done_reason = std::cell::RefCell::new(None);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            run_agent(loaded.engine.as_mut(), &mut session, request, &limits, cancel, &|e| {
                if let AgentEvent::Done { reason } = &e {
                    *done_reason.borrow_mut() = Some(reason.clone());
                }
                on_progress(OrganizeProgress::Agent(e))
            })
        }));
        loaded.last_used = Instant::now();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(e)) if e == CANCELLED => return Err(ERR_CANCELLED.to_string()),
            Ok(Err(e)) => return Err(format!("{ERR_INTERNAL_PREFIX}{e}")),
            Err(panic) => {
                // 推論の途中で落ちたエンジンは状態を信用できない
                *slot = None;
                return Err(format!("{ERR_INTERNAL_PREFIX}{}", panic_message(&*panic)));
            }
        }
        drop(slot);

        let plan = session.build_plan(PlanSource::Local { model }, request);
        let current = read_entries(&root).map_err(|e| format!("{ERR_INTERNAL_PREFIX}{e}"))?;
        let stale = fingerprint(&current) != plan.root_fingerprint;
        let mut validated = validate_plan(plan, &current);
        validated.stale = stale;
        Ok(LocalRunResult { validated, done_reason: done_reason.into_inner() })
    }
}

/// ローカルの実在するフォルダの絶対パス。仮想パス（`archive://`・`mtp://` 等）・相対パス・
/// 存在しないパス・ファイルは [`ERR_INVALID_FOLDER`]。
pub(crate) fn local_folder(folder: &str) -> Result<PathBuf, String> {
    let path = Path::new(folder);
    if folder.contains("://") || !path.is_absolute() || !path.is_dir() {
        return Err(ERR_INVALID_FOLDER.to_string());
    }
    Ok(path.to_path_buf())
}

/// 設定で選ばれ、インストール済みのモデルの (id, パス)。無ければ [`ERR_NO_MODEL`]。
fn selected_model(config_dir: &Path, models_dir: &Path) -> Result<(String, PathBuf), String> {
    let id = load_ai_settings_at(config_dir).local_model.ok_or_else(|| ERR_NO_MODEL.to_string())?;
    match catalog::model_path(models_dir, &id) {
        Some(path) if path.is_file() => Ok((id, path)),
        _ => Err(ERR_NO_MODEL.to_string()),
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_llm::catalog::model_file;
    use crate::local_llm::engine::{ChatMessage, FakeEngine};
    use crate::organize::model::{PlanOp, PlanSource};
    use crate::organize::settings::{save_ai_settings_at, AiSettings};
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    const MODEL: &str = "gpt-oss-20b";
    const OTHER_MODEL: &str = "gemma-4-26b-a4b";
    const SUMMARIZE: &str = r#"{"tool": "summarize", "args": {}}"#;
    const ADD_RULE: &str = r#"{"tool": "add_rule", "args": {"extensions": ["jpg"], "dest": "画像"}}"#;
    const FINISH: &str = r#"{"tool": "finish", "args": {}}"#;

    /// 対象フォルダ・設定フォルダ・モデルフォルダを持つ一時環境。
    struct Env {
        base: PathBuf,
        folder: PathBuf,
        config: PathBuf,
        models: PathBuf,
    }

    impl Env {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!("shirube-llm-runner-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let (folder, config, models) = (base.join("folder"), base.join("config"), base.join("models"));
            for d in [&folder, &config, &models] {
                std::fs::create_dir_all(d).unwrap();
            }
            for f in ["a.jpg", "b.jpg", "memo.txt"] {
                std::fs::write(folder.join(f), b"x").unwrap();
            }
            let env = Env { base, folder, config, models };
            env.install(MODEL);
            env.select(Some(MODEL));
            env
        }

        fn install(&self, id: &str) {
            std::fs::write(model_file(&self.models, id), b"gguf").unwrap();
        }

        fn select(&self, id: Option<&str>) {
            let s = AiSettings { local_model: id.map(str::to_string), ..Default::default() };
            save_ai_settings_at(&self.config, &s).unwrap();
        }

        fn folder(&self) -> String {
            self.folder.to_string_lossy().into_owned()
        }

        fn run(&self, state: &LlmState, folder: &str, loader: &Loader, on_progress: &dyn Fn(OrganizeProgress)) -> Result<ValidatedPlan, String> {
            self.run_full(state, folder, loader, on_progress).map(|r| r.validated)
        }

        fn run_full(&self, state: &LlmState, folder: &str, loader: &Loader, on_progress: &dyn Fn(OrganizeProgress)) -> Result<LocalRunResult, String> {
            state.run(&self.config, &self.models, folder, "画像をまとめて", loader, on_progress)
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// 決め打ちの応答を返す FakeEngine を作るローダー。呼ばれた回数とモデルのパスを記録する。
    struct FakeLoader {
        responses: Vec<&'static str>,
        loads: RefCell<Vec<PathBuf>>,
    }

    impl FakeLoader {
        fn new(responses: &[&'static str]) -> Self {
            Self { responses: responses.to_vec(), loads: RefCell::new(Vec::new()) }
        }

        fn load(&self, path: &Path, _cancel: &AtomicBool) -> Result<Box<dyn ChatEngine>, String> {
            self.loads.borrow_mut().push(path.to_path_buf());
            Ok(Box::new(FakeEngine::new(self.responses.clone())))
        }
    }

    fn no_progress(_: OrganizeProgress) {}

    #[test]
    fn run_returns_a_validated_plan_and_reports_progress() {
        let env = Env::new("happy");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, ADD_RULE, FINISH]);
        let events = RefCell::new(Vec::new());
        let plan = env
            .run(&state, &env.folder(), &|p, c| loader.load(p, c), &|e| events.borrow_mut().push(e))
            .unwrap();

        assert_eq!(plan.plan.source, PlanSource::Local { model: MODEL.to_string() });
        assert_eq!(plan.plan.request, "画像をまとめて");
        assert!(!plan.stale);
        assert!(plan.rejected.is_empty(), "{:?}", plan.rejected);
        let moves = plan.ok.iter().filter(|op| matches!(op, PlanOp::Move { .. })).count();
        assert_eq!(moves, 2, "{:?}", plan.ok);
        assert!(plan.ok.iter().any(|op| matches!(op, PlanOp::Mkdir { path } if path.ends_with("画像"))));
        assert_eq!(*loader.loads.borrow(), vec![model_file(&env.models, MODEL)]);

        // 読み込み中 → ステップ → 終了の順に、camelCase の JSON で届く
        let json: Vec<serde_json::Value> =
            events.borrow().iter().map(|e| serde_json::to_value(e).unwrap()).collect();
        assert_eq!(json[0], serde_json::json!({"kind": "loading", "model": MODEL}));
        assert_eq!(json[1]["kind"], "step");
        assert_eq!(json[1]["tool"], "summarize");
        assert_eq!(json.last().unwrap(), &serde_json::json!({"kind": "done", "reason": "finished"}));
        assert!(!state.is_running());
    }

    #[test]
    fn stale_is_set_when_the_folder_changed_during_the_run() {
        let env = Env::new("stale");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        let new_file = env.folder.join("new.txt");
        let plan = env
            .run(&state, &env.folder(), &|p, c| loader.load(p, c), &|e| {
                if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                    std::fs::write(&new_file, b"y").unwrap();
                }
            })
            .unwrap();
        assert!(plan.stale);
    }

    #[test]
    fn engine_is_reused_while_loaded_and_reloaded_when_the_model_changes() {
        let env = Env::new("reuse");
        env.install(OTHER_MODEL);
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        let events = RefCell::new(Vec::new());
        let record = |e: OrganizeProgress| events.borrow_mut().push(e);

        env.run(&state, &env.folder(), &load, &record).unwrap();
        env.run(&state, &env.folder(), &load, &record).unwrap();
        assert_eq!(loader.loads.borrow().len(), 1);
        let loading = events.borrow().iter().filter(|e| matches!(e, OrganizeProgress::Phase(_))).count();
        assert_eq!(loading, 1, "2 回目は読み込み済みのエンジンを使う");
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));

        env.select(Some(OTHER_MODEL));
        let plan = env.run(&state, &env.folder(), &load, &record).unwrap();
        assert_eq!(plan.plan.source, PlanSource::Local { model: OTHER_MODEL.to_string() });
        assert_eq!(loader.loads.borrow().last().unwrap(), &model_file(&env.models, OTHER_MODEL));
        assert_eq!(state.loaded_model().as_deref(), Some(OTHER_MODEL));
    }

    #[test]
    fn second_run_while_running_is_busy() {
        let env = Env::new("busy");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        let nested = RefCell::new(None);
        let first = env.run(&state, &env.folder(), &load, &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                *nested.borrow_mut() = Some(env.run(&state, &env.folder(), &load, &no_progress));
            }
        });
        assert!(first.is_ok(), "{first:?}");
        assert_eq!(nested.into_inner().unwrap().unwrap_err(), ERR_BUSY);
        // 終われば次を受け付ける
        assert!(!state.is_running());
    }

    #[test]
    fn cancel_during_the_agent_returns_cancelled() {
        let env = Env::new("cancel");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, SUMMARIZE, FINISH]);
        let result = env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                state.cancel();
            }
        });
        assert_eq!(result.unwrap_err(), ERR_CANCELLED);
        assert!(!state.is_running());
        // エンジンは読み込み済みのまま残し、キャンセルは次の実行に持ち越さない
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));
        assert!(env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &no_progress).is_ok());
        assert_eq!(loader.loads.borrow().len(), 1);
    }

    #[test]
    fn cancel_during_loading_returns_cancelled_and_keeps_no_engine() {
        let env = Env::new("cancel-load");
        let state = LlmState::default();
        let result = env.run(
            &state,
            &env.folder(),
            &|_, cancel: &AtomicBool| {
                if cancel.load(Ordering::Relaxed) {
                    Err(CANCELLED.to_string())
                } else {
                    Ok(Box::new(FakeEngine::new([FINISH])) as Box<dyn ChatEngine>)
                }
            },
            &|e| {
                if matches!(e, OrganizeProgress::Phase(RunPhase::Loading { .. })) {
                    state.cancel();
                }
            },
        );
        assert_eq!(result.unwrap_err(), ERR_CANCELLED);
        assert_eq!(state.loaded_model(), None);
        assert!(!state.is_running());
    }

    #[test]
    fn load_failure_is_reported_with_its_detail() {
        let env = Env::new("load-fail");
        let state = LlmState::default();
        let result = env.run(&state, &env.folder(), &|_, _| Err("bad gguf".to_string()), &no_progress);
        assert_eq!(result.unwrap_err(), format!("{ERR_LOAD_FAILED_PREFIX}bad gguf"));
        assert_eq!(state.loaded_model(), None);
        assert!(!state.is_running());
    }

    #[test]
    fn unsupported_cpu_is_reported_with_the_missing_features() {
        let env = Env::new("cpu-unsupported");
        let state = LlmState::default();
        let loader = |_: &Path, _: &AtomicBool| Err(format!("{CPU_UNSUPPORTED_PREFIX}AVX2, FMA"));
        let result = env.run(&state, &env.folder(), &loader, &no_progress);
        assert_eq!(result.unwrap_err(), format!("{ERR_CPU_UNSUPPORTED_PREFIX}AVX2, FMA"));
        assert_eq!(state.loaded_model(), None);
        assert!(!state.is_running());
    }

    #[test]
    fn missing_or_uninstalled_model_is_no_model() {
        let env = Env::new("no-model");
        let state = LlmState::default();
        let calls = Cell::new(0);
        let loader = |_: &Path, _: &AtomicBool| -> Result<Box<dyn ChatEngine>, String> {
            calls.set(calls.get() + 1);
            Ok(Box::new(FakeEngine::new([FINISH])))
        };

        env.select(None);
        assert_eq!(env.run(&state, &env.folder(), &loader, &no_progress).unwrap_err(), ERR_NO_MODEL);
        // カタログ外の id
        env.select(Some("../evil"));
        assert_eq!(env.run(&state, &env.folder(), &loader, &no_progress).unwrap_err(), ERR_NO_MODEL);
        // 未インストール
        env.select(Some(OTHER_MODEL));
        assert_eq!(env.run(&state, &env.folder(), &loader, &no_progress).unwrap_err(), ERR_NO_MODEL);
        assert_eq!(calls.get(), 0);
        assert!(!state.is_running());
    }

    #[test]
    fn virtual_missing_and_non_directory_folders_are_rejected() {
        let env = Env::new("folder");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        let archive = format!("archive://{}!/", env.folder.join("a.zip").display());
        let file = env.folder.join("memo.txt").to_string_lossy().into_owned();
        let missing = env.folder.join("missing").to_string_lossy().into_owned();
        for folder in [archive.as_str(), "mtp://device/storage", "kf://x", "relative/dir", "", &file, &missing] {
            assert_eq!(
                env.run(&state, folder, &load, &no_progress).unwrap_err(),
                ERR_INVALID_FOLDER,
                "{folder}"
            );
        }
        assert!(loader.loads.borrow().is_empty());
        assert!(!state.is_running());
    }

    /// 応答の生成でパニックするエンジン。
    struct PanickingEngine;
    impl ChatEngine for PanickingEngine {
        fn complete(&mut self, _: &[ChatMessage], _: Option<&str>, _: u32, _: &AtomicBool) -> Result<String, String> {
            panic!("boom");
        }
        fn context_len(&self) -> u32 {
            8192
        }
    }

    #[test]
    fn panic_in_the_engine_becomes_an_error_and_drops_the_engine() {
        let env = Env::new("panic");
        let state = LlmState::default();
        let result = env.run(&state, &env.folder(), &|_, _| Ok(Box::new(PanickingEngine)), &no_progress);
        let err = result.unwrap_err();
        assert!(err.starts_with(ERR_INTERNAL_PREFIX) && err.contains("boom"), "{err}");
        assert_eq!(state.loaded_model(), None);
        assert!(!state.is_running());

        // 落ちた後も次の実行を受け付ける
        let loader = FakeLoader::new(&[FINISH]);
        assert!(env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &no_progress).is_ok());
    }

    #[test]
    fn panic_in_the_loader_becomes_an_error() {
        let env = Env::new("panic-load");
        let state = LlmState::default();
        let result = env.run(&state, &env.folder(), &|_, _| panic!("load boom"), &no_progress);
        let err = result.unwrap_err();
        assert!(err.starts_with(ERR_INTERNAL_PREFIX) && err.contains("load boom"), "{err}");
        assert!(!state.is_running());
    }

    #[test]
    fn engine_is_unloaded_after_five_idle_minutes() {
        let env = Env::new("idle");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        let before = Instant::now();
        env.run(&state, &env.folder(), &load, &no_progress).unwrap();
        let after = Instant::now();

        assert_eq!(IDLE_UNLOAD, Duration::from_secs(5 * 60));
        // 最後の使用から 5 分経つまでは残す
        assert!(!state.unload_if_idle(before + IDLE_UNLOAD - Duration::from_secs(1)));
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));
        // 5 分経ったら解放する
        assert!(state.unload_if_idle(after + IDLE_UNLOAD));
        assert_eq!(state.loaded_model(), None);
        assert!(!state.unload_if_idle(after + IDLE_UNLOAD * 2), "解放済みなら何もしない");

        // 次の実行で読み込み直す
        env.run(&state, &env.folder(), &load, &no_progress).unwrap();
        assert_eq!(loader.loads.borrow().len(), 2);
    }

    #[test]
    fn run_result_carries_the_done_reason() {
        let env = Env::new("done-reason");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        let r = env.run_full(&state, &env.folder(), &|p, c| loader.load(p, c), &no_progress).unwrap();
        assert_eq!(r.done_reason.as_deref(), Some(crate::local_llm::agent::DONE_FINISHED));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["doneReason"], "finished");
        assert!(json["validated"]["plan"].is_object());
    }

    #[test]
    fn cancel_while_idle_is_a_no_op_and_does_not_cancel_the_next_run() {
        let env = Env::new("cancel-idle");
        let state = LlmState::default();
        state.cancel();
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        assert!(env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &no_progress).is_ok());
    }

    #[test]
    fn cancel_at_the_end_of_a_run_does_not_reach_the_next_run() {
        let env = Env::new("cancel-late");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        // 終了の通知（エージェントは終わっている）の時点でのキャンセル
        env.run(&state, &env.folder(), &load, &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Done { .. })) {
                state.cancel();
            }
        })
        .unwrap();
        assert!(!state.inner.cancel.load(Ordering::Relaxed));
        // 別スレッドから連続でキャンセルしても、実行していない間は何も残らない
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    state.cancel();
                }
            });
            std::thread::sleep(Duration::from_millis(50));
            stop.store(true, Ordering::Relaxed);
        });
        assert!(!state.inner.cancel.load(Ordering::Relaxed));
        assert!(env.run(&state, &env.folder(), &load, &no_progress).is_ok());
    }

    #[test]
    fn cancel_flag_is_cleared_when_the_run_ends() {
        let env = Env::new("cancel-clear");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[SUMMARIZE, SUMMARIZE, FINISH]);
        let r = env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                state.cancel();
            }
        });
        assert_eq!(r.unwrap_err(), ERR_CANCELLED);
        assert!(!state.inner.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn unload_releases_the_engine_and_refuses_while_running() {
        let env = Env::new("unload");
        let state = LlmState::default();
        // 解放後の実行では読み込み直すので、エンジンは毎回この応答の頭から使う
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        env.run(&state, &env.folder(), &load, &no_progress).unwrap();
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));
        state.unload().unwrap();
        assert_eq!(state.loaded_model(), None);

        // 実行中は解放も中の処理もしない
        let during = RefCell::new(None);
        let ran = Cell::new(false);
        env.run(&state, &env.folder(), &load, &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                *during.borrow_mut() = Some(state.with_unloaded(|| ran.set(true)));
            }
        })
        .unwrap();
        assert_eq!(during.into_inner().unwrap().unwrap_err(), ERR_IN_USE);
        assert!(!ran.get());
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));
        assert!(!state.is_running());
    }

    #[test]
    fn holds_model_reports_the_loaded_and_running_model() {
        let env = Env::new("holds");
        env.install(OTHER_MODEL);
        let state = LlmState::default();
        assert!(!state.holds_model(MODEL));
        let loader = FakeLoader::new(&[SUMMARIZE, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        let during = RefCell::new(None);
        env.run(&state, &env.folder(), &load, &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                *during.borrow_mut() = Some((state.holds_model(MODEL), state.holds_model(OTHER_MODEL)));
            }
        })
        .unwrap();
        assert_eq!(during.into_inner(), Some((true, false)), "実行中は使っているモデルだけ");
        assert!(state.holds_model(MODEL), "読み込み済み");
        assert!(!state.holds_model(OTHER_MODEL));
        state.unload().unwrap();
        assert!(!state.holds_model(MODEL));
    }

    #[test]
    fn runs_are_refused_while_unloaded_work_is_in_progress() {
        let env = Env::new("unload-busy");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH]);
        let inner = state
            .with_unloaded(|| env.run(&state, &env.folder(), &|p, c| loader.load(p, c), &no_progress))
            .unwrap();
        assert_eq!(inner.unwrap_err(), ERR_BUSY);
        assert!(!state.is_running());
    }

    /// cancel が立つまで（`hold` の間は立っても）応答を返さないエンジン。
    struct WaitingEngine {
        started: std::sync::mpsc::Sender<()>,
        hold: Duration,
    }
    impl ChatEngine for WaitingEngine {
        fn complete(&mut self, _: &[ChatMessage], _: Option<&str>, _: u32, cancel: &AtomicBool) -> Result<String, String> {
            let _ = self.started.send(());
            let start = Instant::now();
            while !cancel.load(Ordering::Relaxed) || start.elapsed() < self.hold {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(CANCELLED.to_string())
        }
        fn context_len(&self) -> u32 {
            8192
        }
    }

    fn run_waiting(env: &Env, state: &LlmState, hold: Duration) -> std::thread::JoinHandle<Result<ValidatedPlan, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (state2, folder, config, models) = (state.clone(), env.folder(), env.config.clone(), env.models.clone());
        let handle = std::thread::spawn(move || {
            let tx = Mutex::new(Some(tx));
            let loader = move |_: &Path, _: &AtomicBool| -> Result<Box<dyn ChatEngine>, String> {
                let started = tx.lock().unwrap().take().unwrap();
                Ok(Box::new(WaitingEngine { started, hold }))
            };
            state2.run(&config, &models, &folder, "x", &loader, &no_progress).map(|r| r.validated)
        });
        rx.recv_timeout(Duration::from_secs(10)).expect("engine started");
        handle
    }

    #[test]
    fn shutdown_cancels_a_running_organize_and_releases_the_engine() {
        let env = Env::new("shutdown");
        let state = LlmState::default();
        let handle = run_waiting(&env, &state, Duration::ZERO);
        assert!(state.shutdown(SHUTDOWN_WAIT));
        assert_eq!(state.loaded_model(), None);
        assert_eq!(handle.join().unwrap().unwrap_err(), ERR_CANCELLED);
    }

    #[test]
    fn shutdown_gives_up_after_the_wait_limit() {
        let env = Env::new("shutdown-timeout");
        let state = LlmState::default();
        let handle = run_waiting(&env, &state, Duration::from_millis(800));
        let start = Instant::now();
        assert!(!state.shutdown(Duration::from_millis(100)));
        assert!(start.elapsed() < Duration::from_millis(700));
        assert_eq!(handle.join().unwrap().unwrap_err(), ERR_CANCELLED);
        // 実行が終われば解放できる
        assert!(state.shutdown(Duration::ZERO));
        assert_eq!(state.loaded_model(), None);
    }

    #[test]
    fn shutdown_without_an_engine_is_ok() {
        assert!(LlmState::default().shutdown(Duration::ZERO));
    }

    #[test]
    fn engine_in_use_is_not_unloaded() {
        let env = Env::new("idle-busy");
        let state = LlmState::default();
        let loader = FakeLoader::new(&[FINISH, SUMMARIZE, FINISH]);
        let load = |p: &Path, c: &AtomicBool| loader.load(p, c);
        env.run(&state, &env.folder(), &load, &no_progress).unwrap();
        let unloaded = Cell::new(None);
        env.run(&state, &env.folder(), &load, &|e| {
            if matches!(e, OrganizeProgress::Agent(AgentEvent::Step { .. })) {
                unloaded.set(Some(state.unload_if_idle(Instant::now() + IDLE_UNLOAD * 10)));
            }
        })
        .unwrap();
        assert_eq!(unloaded.get(), Some(false));
        assert_eq!(state.loaded_model().as_deref(), Some(MODEL));
    }
}
