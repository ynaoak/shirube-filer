//! `--mcp` で起動したときの stdio MCP サーバー（rmcp のグルー）。道具の中身は `mcp_core.rs`。
//! stdout は MCP のフレーム専用。ログは stderr に出す。

use super::mcp_core::McpCore;
use super::settings::load_ai_settings_at;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, InitializeRequestParams,
    InitializeResult, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct OrganizeServer {
    core: Arc<Mutex<McpCore>>,
    /// 道具の一覧を、実行中の道具の終了を待たずに返すため（core のロックを取らない）
    config_dir: PathBuf,
}

impl OrganizeServer {
    fn lock(&self) -> std::sync::MutexGuard<'_, McpCore> {
        // 道具の途中で panic しても状態は壊れない（セッションは読み取り専用の下書き）ので続行する
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ServerHandler for OrganizeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("shirube-filer", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Tools to draft a plan for organizing a folder the user allowed in shirube-filer. \
                 Typical flow: list_allowed_folders, summarize (or list_dir and the other read tools), \
                 add_rule / assign / plan_*, preview, submit_plan. \
                 Nothing is moved or changed by these tools; the user reviews and applies the plan in shirube-filer.",
            )
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        self.lock().set_client_name(request.client_info.name.clone());
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // 中身を読む道具の有無は、呼ばれた時点の設定で決める。長い道具の実行中でも待たないよう core はロックしない
        let tools = McpCore::tool_specs(&load_ai_settings_at(&self.config_dir))
            .into_iter()
            .map(|s| {
                let schema = match s.input_schema {
                    serde_json::Value::Object(m) => m,
                    _ => serde_json::Map::new(),
                };
                Tool::new(s.name, s.description, Arc::new(schema))
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments.map(serde_json::Value::Object).unwrap_or(serde_json::Value::Null);
        let core = self.core.clone();
        let name = request.name.to_string();
        // 道具はディスクを読むので、非同期ランタイムのワーカーを塞がない
        let out = tokio::task::spawn_blocking(move || {
            core.lock().unwrap_or_else(|e| e.into_inner()).call(&name, args)
        })
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        // 道具のエラーは利用者（AI）に読ませたいので、プロトコルエラーではなく isError の結果で返す
        Ok(match out {
            Ok(v) => CallToolResult::success(vec![ContentBlock::text(v.to_string())]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
        }
        .into())
    }
}

/// stdin/stdout で MCP を話し、クライアントが切断するまで戻らない。戻り値はプロセスの終了コード。
pub fn run(config_dir: PathBuf) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("shirube-filer --mcp: failed to start runtime: {e}");
            return 1;
        }
    };
    let server = OrganizeServer { core: Arc::new(Mutex::new(McpCore::new(config_dir.clone()))), config_dir };
    let code = rt.block_on(async move {
        let service = match server.serve(rmcp::transport::stdio()).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("shirube-filer --mcp: failed to initialize: {e}");
                return 1;
            }
        };
        match service.waiting().await {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("shirube-filer --mcp: server task failed: {e}");
                1
            }
        }
    });
    // stdin の読み込み待ちが残っていてもすぐ終わる
    rt.shutdown_background();
    code
}
