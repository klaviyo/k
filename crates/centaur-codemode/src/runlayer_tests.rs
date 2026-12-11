//! Tests for the `connectors/runlayer` Code Mode connector: MCP lifecycle,
//! SSE/JSON replies, batching, error/connect-URL handling, URL validation, and
//! tenancy-proxy routing through `serve-executor`.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use centaur_codemode_protocol::token::{
    ToolPolicy, TurnGrant, TurnTokenSigner, TurnTokenVerifier, testing,
};
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Module, Promise};
use serde_json::{Value, json};

use crate::{catalog::Catalog, engine::Engine, executor};

fn repo_connectors_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../connectors")
}

#[test]
fn runlayer_connector_loads_and_generates_brief() {
    let catalog = Catalog::load(&[repo_connectors_dir()], true).unwrap();
    let connector = catalog
        .connectors
        .get("runlayer")
        .expect("runlayer connector present in catalog");
    let names: Vec<&str> = connector
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    for expected in ["discover", "search", "call", "batch"] {
        assert!(
            names.contains(&expected),
            "missing exported tool {expected:?} in {names:?}"
        );
    }
    for function in &connector.functions {
        assert!(
            !function.doc.is_empty(),
            "runlayer.{} needs a JSDoc comment",
            function.name
        );
    }
    assert!(
        connector
            .declarations
            .contains("export interface RunlayerTool")
    );
    assert!(!connector.declarations.contains("ctx"));
}

/// Evaluate an async JS test script against the compiled `connectors/runlayer`
/// bytecode in QuickJS.
async fn run_js_against_runlayer(driver: &str) -> Value {
    let catalog = Catalog::load(&[repo_connectors_dir()], true).unwrap();
    let connector = catalog.connectors.get("runlayer").unwrap();
    let bytecode = connector.bytecode.clone();
    let runtime = AsyncRuntime::new().unwrap();
    let context = AsyncContext::full(&runtime).await.unwrap();
    let driver = driver.to_owned();

    let json_text: String = context
        .async_with(async |ctx| {
            // SAFETY: bytecode was written by Catalog::load in this process.
            let module = unsafe { Module::load(ctx.clone(), &bytecode) }
                .catch(&ctx)
                .unwrap();
            let (evaluated, promise) = module.eval().catch(&ctx).unwrap();
            promise.into_future::<()>().await.catch(&ctx).unwrap();
            let ns = evaluated.namespace().catch(&ctx).unwrap();
            ctx.globals().set("runlayer", ns).unwrap();

            let script = format!("(async () => {{ {driver} }})().then((v) => JSON.stringify(v))");
            let result_promise: Promise = ctx.eval(script).catch(&ctx).unwrap();
            result_promise
                .into_future::<String>()
                .await
                .catch(&ctx)
                .unwrap()
        })
        .await
        .unwrap();

    serde_json::from_str(&json_text).unwrap()
}

#[tokio::test]
async fn runlayer_mcp_lifecycle_sse_batch_and_errors() {
    let result = run_js_against_runlayer(
        r#"
        const MCP_URL = "https://tenant.runlayer.com/mcp";
        const CONSOLE_URL = "http://console.local";
        const START_URL = "https://console.test/oauth/runlayer/start";
        const WIDGET_TOOL = {
          name: "read_widget",
          description: "Read one widget by id",
          inputSchema: { type: "object", properties: { id: { type: "integer" } }, required: ["id"] },
        };
        const SEARCH_TOOL = {
          name: "search_tools",
          description: "Search nested Runlayer tools",
          inputSchema: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
        };
        const EXEC_TOOL = {
          name: "execute_tool",
          description: "Execute a discovered nested tool",
          inputSchema: { type: "object", properties: { tool_name: { type: "string" }, arguments: { type: "object" } } },
        };

        function makeResponse(status, body, headers = {}) {
          const normalized = {};
          for (const [k, v] of Object.entries(headers)) normalized[k.toLowerCase()] = v;
          const textBody = typeof body === "string" ? body : JSON.stringify(body);
          return {
            status,
            ok: status >= 200 && status < 300,
            headers: normalized,
            async text() { return textBody; },
            async json() { return JSON.parse(textBody); },
            async bytes() { return new Uint8Array(0); },
          };
        }

        function makeCtx(handler) {
          return {
            env: { CENTAUR_CONSOLE_URL: CONSOLE_URL },
            context: null,
            files: null,
            async fetch(url, init = {}) {
              return handler(url, init);
            },
          };
        }

        const oauthCatalog = {
          data: [
            { slug: "other", owner_only: true, resource: "https://other.example/mcp" },
            { slug: "runlayer", owner_only: false, resource: "https://wrong.example/mcp" },
            { slug: "runlayer", owner_only: true, resource: MCP_URL, start_url: START_URL },
          ],
        };

        // 1. Full discover lifecycle: oauth_apps -> initialize (2025-06-18) ->
        //    notifications/initialized -> paginated tools/list -> DELETE teardown,
        //    never sending Authorization.
        {
          const seen = [];
          const ctx = makeCtx((url, init) => {
            const headers = {};
            for (const [k, v] of Object.entries(init.headers || {})) headers[k.toLowerCase()] = v;
            if ("authorization" in headers) throw new Error("unexpected Authorization header");
            const method = (init.method || "GET").toUpperCase();
            const parsed = init.body ? JSON.parse(init.body) : null;
            seen.push({ method, url, headers, body: parsed });

            if (url === `${CONSOLE_URL}/api/v1/sandbox/oauth_apps`) {
              return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            }
            if (method === "DELETE") {
              if (headers["mcp-session-id"] !== "person-session") throw new Error("missing session on DELETE");
              return makeResponse(204, "");
            }
            if (parsed.method === "initialize") {
              return makeResponse(
                200,
                { jsonrpc: "2.0", id: parsed.id, result: { protocolVersion: "2025-06-18" } },
                { "content-type": "application/json", "mcp-session-id": "person-session" },
              );
            }
            if (headers["mcp-session-id"] !== "person-session") throw new Error("missing session header");
            if (headers["mcp-protocol-version"] !== "2025-06-18") throw new Error("protocol not negotiated");
            if (parsed.method === "notifications/initialized") {
              return makeResponse(202, "");
            }
            if (parsed.method === "tools/list") {
              if (!parsed.params.cursor) {
                return makeResponse(
                  200,
                  { jsonrpc: "2.0", id: parsed.id, result: { tools: [], nextCursor: "page-2" } },
                  { "content-type": "application/json" },
                );
              }
              return makeResponse(
                200,
                { jsonrpc: "2.0", id: parsed.id, result: { tools: [WIDGET_TOOL] } },
                { "content-type": "application/json" },
              );
            }
            throw new Error(`unexpected method: ${parsed.method}`);
          });

          const out = await runlayer.discover({}, ctx);
          if (out.tools.length !== 1 || out.tools[0].name !== "read_widget") {
            throw new Error(`discover mismatch: ${JSON.stringify(out)}`);
          }
          if (seen[seen.length - 1].method !== "DELETE") {
            throw new Error("expected DELETE session teardown");
          }
        }

        // 2. search: delegates to search_tools when advertised, falls back to local filtering when absent.
        {
          const ctxWithSearch = makeCtx((url, init) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            if ((init.method || "GET") === "DELETE") return makeResponse(204, "");
            const body = JSON.parse(init.body);
            if (body.method === "initialize") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { protocolVersion: "2025-03-26" } }, { "content-type": "application/json", "mcp-session-id": "s2" });
            }
            if (body.method === "notifications/initialized") return makeResponse(202, "");
            if (body.method === "tools/list") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { tools: [SEARCH_TOOL, EXEC_TOOL] } }, { "content-type": "application/json" });
            }
            if (body.method === "tools/call" && body.params.name === "search_tools") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { content: [{ type: "text", text: `matched:${body.params.arguments.query}` }] } }, { "content-type": "application/json" });
            }
            throw new Error(`unexpected: ${body.method}`);
          });
          const res = await runlayer.search({ query: "chronosphere logs" }, ctxWithSearch);
          if (res.results.content[0].text !== "matched:chronosphere logs") {
            throw new Error(`search_tools delegation failed: ${JSON.stringify(res)}`);
          }

          const ctxLocalFilter = makeCtx((url, init) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            const body = JSON.parse(init.body);
            if (body.method === "initialize") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { protocolVersion: "2025-03-26" } }, { "content-type": "application/json" });
            }
            if (body.method === "notifications/initialized") return makeResponse(202, "");
            if (body.method === "tools/list") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { tools: [WIDGET_TOOL, EXEC_TOOL] } }, { "content-type": "application/json" });
            }
            throw new Error(`unexpected: ${body.method}`);
          });
          const localRes = await runlayer.search({ query: "WIDGET id" }, ctxLocalFilter);
          if (!Array.isArray(localRes.results) || localRes.results.length !== 1 || localRes.results[0].name !== "read_widget") {
            throw new Error(`local search fallback failed: ${JSON.stringify(localRes)}`);
          }
        }

        // 3. call: SSE reply preserves approval_required & skips notifications; rejects unknown tool & non-object args.
        {
          const ctxSse = makeCtx((url, init) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            const body = JSON.parse(init.body);
            if (body.method === "initialize") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { protocolVersion: "2025-03-26" } }, { "content-type": "application/json" });
            }
            if (body.method === "notifications/initialized") return makeResponse(202, "");
            if (body.method === "tools/list") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { tools: [WIDGET_TOOL] } }, { "content-type": "application/json" });
            }
            if (body.method === "tools/call") {
              const payload = { jsonrpc: "2.0", id: body.id, result: { isError: true, approval_required: true } };
              return makeResponse(
                200,
                `data: {"jsonrpc":"2.0","method":"notifications/progress"}\n\ndata: ${JSON.stringify(payload)}\n\n`,
                { "content-type": "text/event-stream; charset=utf-8" },
              );
            }
            throw new Error(`unexpected: ${body.method}`);
          });
          const sseOut = await runlayer.call({ name: "read_widget", arguments: { id: 1 } }, ctxSse);
          if (!sseOut.result.approval_required) {
            throw new Error(`SSE result mismatch: ${JSON.stringify(sseOut)}`);
          }

          let unknownErr = "";
          try {
            await runlayer.call({ name: "invented", arguments: {} }, ctxSse);
          } catch (e) {
            unknownErr = String(e.message || e);
          }
          if (!unknownErr.includes("Unknown tool")) throw new Error(`expected Unknown tool, got: ${unknownErr}`);

          let badArgsErr = "";
          try {
            await runlayer.call({ name: "read_widget", arguments: ["not-an-object"] }, ctxSse);
          } catch (e) {
            badArgsErr = String(e.message || e);
          }
          if (!badArgsErr.includes("JSON object")) throw new Error(`expected JSON object error, got: ${badArgsErr}`);
        }

        // 4. batch: single initialize + single tools/list across multiple calls, isolating errors.
        {
          let initCount = 0;
          let listCount = 0;
          const ctxBatch = makeCtx((url, init) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            if ((init.method || "GET") === "DELETE") return makeResponse(204, "");
            const body = JSON.parse(init.body);
            if (body.method === "initialize") {
              initCount += 1;
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { protocolVersion: "2025-03-26" } }, { "content-type": "application/json", "mcp-session-id": "sb" });
            }
            if (body.method === "notifications/initialized") return makeResponse(202, "");
            if (body.method === "tools/list") {
              listCount += 1;
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { tools: [WIDGET_TOOL] } }, { "content-type": "application/json" });
            }
            if (body.method === "tools/call") {
              return makeResponse(200, { jsonrpc: "2.0", id: body.id, result: { id: body.params.arguments.id } }, { "content-type": "application/json" });
            }
            throw new Error(`unexpected: ${body.method}`);
          });
          const batchOut = await runlayer.batch(
            {
              calls: [
                { name: "read_widget", arguments: { id: 1 } },
                { name: "unknown_tool", arguments: {} },
                { name: "read_widget", arguments: { id: 2 } },
              ],
            },
            ctxBatch,
          );
          if (initCount !== 1 || listCount !== 1) {
            throw new Error(`batch should initialize/list once, got init=${initCount} list=${listCount}`);
          }
          if (
            batchOut.results[0].result.id !== 1 ||
            !batchOut.results[1].error.includes("Unknown tool") ||
            batchOut.results[2].result.id !== 2
          ) {
            throw new Error(`batch results mismatch: ${JSON.stringify(batchOut)}`);
          }
        }

        // 5. 401/403/500: surfaces X-Runlayer-Connect-URL (or falls back to start_url) and never replays.
        for (const status of [401, 403, 500]) {
          let mcpCalls = 0;
          const connectHeader = "https://tenant.runlayer.com/connect?server=chronosphere";
          const ctxErr = makeCtx((url) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            mcpCalls += 1;
            return makeResponse(status, "nope", { "x-runlayer-connect-url": connectHeader });
          });
          let msg = "";
          try {
            await runlayer.discover({}, ctxErr);
          } catch (e) {
            msg = String(e.message || e);
          }
          if (!msg.includes(connectHeader)) {
            throw new Error(`status ${status} missing connect URL: ${msg}`);
          }
          if (mcpCalls !== 1) {
            throw new Error(`status ${status} replayed (${mcpCalls} calls)`);
          }
        }

        // 6. Invalid X-Runlayer-Connect-URL header is ignored in favor of Console start_url.
        {
          const ctxBadHeader = makeCtx((url) => {
            if (url.endsWith("/oauth_apps")) return makeResponse(200, oauthCatalog, { "content-type": "application/json" });
            return makeResponse(401, "", { "x-runlayer-connect-url": "javascript:alert(1)" });
          });
          let msg = "";
          try {
            await runlayer.discover({}, ctxBadHeader);
          } catch (e) {
            msg = String(e.message || e);
          }
          if (!msg.includes(START_URL) || msg.includes("javascript:")) {
            throw new Error(`unsafe connect header leaked: ${msg}`);
          }
        }

        // 7. URL validation rejects non-https, userinfo, non-443 port, query, fragment, and non-/mcp paths.
        const badUrls = [
          "http://tenant.runlayer.com/mcp",
          "https://user:pass@tenant.runlayer.com/mcp",
          "https://tenant.runlayer.com:8443/mcp",
          "https://tenant.runlayer.com/mcp?foo=bar",
          "https://tenant.runlayer.com/mcp#frag",
          "https://tenant.runlayer.com/other",
          "https://tenant.runlayer.com/mcp ",
        ];
        for (const bad of badUrls) {
          let mcpTouched = false;
          const ctxBadUrl = makeCtx((url) => {
            if (url.endsWith("/oauth_apps")) {
              return makeResponse(
                200,
                { data: [{ slug: "runlayer", owner_only: true, resource: bad }] },
                { "content-type": "application/json" },
              );
            }
            mcpTouched = true;
            return makeResponse(200, {});
          });
          let msg = "";
          try {
            await runlayer.discover({}, ctxBadUrl);
          } catch (e) {
            msg = String(e.message || e);
          }
          if (!msg.includes("no valid HTTPS MCP URL") || mcpTouched) {
            throw new Error(`bad URL not rejected (${bad}): msg=${msg} touched=${mcpTouched}`);
          }
        }

        return { ok: true };
        "#,
    )
    .await;

    assert_eq!(result, json!({ "ok": true }));
}

/// Proves that `tools.runlayer` inside `serve-executor` routes both Console's
/// `/api/v1/sandbox/oauth_apps` lookup and the HTTPS CONNECT tunnel to the
/// tenant MCP host through the tenancy iron-proxy carrying the turn token
/// (including `requester`).
#[tokio::test]
async fn runlayer_executor_routes_console_and_mcp_through_tenancy_proxy() {
    type Seen = Arc<Mutex<Vec<(String, String, String)>>>;
    let seen: Seen = Arc::default();
    let record = seen.clone();

    let proxy_app = Router::new().fallback(move |request: Request| {
        let record = record.clone();
        async move {
            let auth = request
                .headers()
                .get("proxy-authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            record.lock().unwrap().push((
                request.method().to_string(),
                request.uri().to_string(),
                auth,
            ));
            if request.method() == Method::CONNECT {
                return StatusCode::FORBIDDEN.into_response();
            }
            match request.uri().path() {
                "/api/v1/sandbox/permissions" => {
                    axum::Json(json!({ "data": { "principal_id": "prn_channel" } })).into_response()
                }
                "/api/v1/sandbox/oauth_apps" => axum::Json(json!({
                    "data": [{
                        "slug": "runlayer",
                        "owner_only": true,
                        "resource": "https://tenant.runlayer.com/mcp",
                        "start_url": "https://console.test/oauth/runlayer/start",
                    }]
                }))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr: SocketAddr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(proxy_listener, proxy_app).await.unwrap() });

    let catalog = Catalog::load(&[repo_connectors_dir()], true).unwrap();
    let engine = Engine::new(Arc::new(catalog), None, None, None).unwrap();
    let (private, public) = testing::pair();
    let exec_app = executor::router(
        engine,
        executor::Config {
            verifier: TurnTokenVerifier::from_pem(public.as_bytes()).unwrap(),
            proxy_url: format!("http://{proxy_addr}"),
            console_url: Some("http://console.test".to_owned()),
            max_cells: 4,
        },
    );
    let exec_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let exec_addr: SocketAddr = exec_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(exec_listener, exec_app).await.unwrap() });

    let signer = TurnTokenSigner::from_pem(private.as_bytes()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let token = signer
        .sign(
            &TurnGrant {
                principal: "prn_channel".to_owned(),
                fallback_principal: None,
                requester: Some("prn_user".to_owned()),
                thread_key: "slack:T1:C1:1234.56".to_owned(),
                execution_id: "exe_runlayer".to_owned(),
                tools: ToolPolicy {
                    allowlist: Some(vec!["runlayer".to_owned()]),
                    blocklist: None,
                },
            },
            now,
        )
        .unwrap()
        .0;

    // `CONNECT` is refused by the fake proxy with 403, so `discover` fails at
    // transport after both requests reach the proxy with the turn token.
    let response: Value = reqwest::Client::new()
        .post(format!("http://{exec_addr}/v1/exec"))
        .bearer_auth(&token)
        .json(&json!({
            "code": r#"try { return await tools.runlayer.discover({}); } catch (e) { return { error: String(e.message || e) }; }"#,
            "cell_id": "call_runlayer",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(response["ok"], true, "{response}");
    let err = response["result"]["error"].as_str().unwrap_or("");
    assert!(err.contains("Runlayer transport failed"), "{response}");

    let expected_auth = format!("Bearer {token}");
    let requests = seen.lock().unwrap().clone();
    assert!(
        requests.iter().any(|(method, uri, auth)| {
            method == "GET" && uri.contains("/api/v1/sandbox/oauth_apps") && *auth == expected_auth
        }),
        "expected GET /api/v1/sandbox/oauth_apps through proxy with turn token: {requests:?}"
    );
    assert!(
        requests.iter().any(|(method, uri, auth)| {
            method == "CONNECT" && uri == "tenant.runlayer.com:443" && *auth == expected_auth
        }),
        "expected CONNECT tenant.runlayer.com:443 through proxy with turn token: {requests:?}"
    );
}
