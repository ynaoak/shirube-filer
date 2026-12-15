//! 組み込みローカル LLM による「AI で整理」。llama.cpp（llama-cpp-2 クレート）をプロセス内で動かす。
//!
//! - engine: 会話エンジン（`ChatEngine` / `LlamaEngine`）。template・grammar はその補助。
//! - agent: 整理用の道具をモデルに呼ばせるループ（prompt はその指示文）。
//! - runner: エンジンの読み込み・解放と、整理の実行（同時に 1 件）・キャンセル。
//! - catalog / download: 使えるモデルの一覧と、再開可能なダウンロード。
//! - commands: 以上を呼ぶ Tauri コマンド。
//!
//! 同じバイナリが `--mcp` で stdio の MCP サーバーとしても動くため、ここから stdout へは
//! 何も書かない（llama.cpp のログはコールバックで受けて出力せず、ERROR の直近数行だけを
//! 読み込み失敗のメッセージ用に保持する。engine.rs の `backend` 参照）。

pub mod agent;
pub mod catalog;
pub mod commands;
pub mod download;
pub mod engine;
mod grammar;
mod prompt;
pub mod runner;
mod template;
