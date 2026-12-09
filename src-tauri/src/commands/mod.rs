use crate::{
    body::{self, BodyView},
    protocol::session::Result,
    remote::server::Remote,
    session::{Library, QueryPage, SessionSummary},
    storage,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{State, ipc::Channel};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn popup_context_menu(
    webview: tauri::Webview,
    window: tauri::Window,
    rid: u32,
    x: f64,
    y: f64,
) -> Result<()> {
    use tauri::{Manager, menu::ContextMenu};
    // Native menu tracking runs a nested event loop on macOS. Release the
    // resource table before entering it so concurrent IPC cannot deadlock it.
    let menu = {
        let resources = webview.resources_table();
        resources
            .get::<tauri::menu::Menu<tauri::Wry>>(rid)
            .map_err(|error| error.to_string())?
    };
    tauri::async_runtime::spawn_blocking(move || {
        menu.popup_at(window, tauri::LogicalPosition::new(x, y))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[derive(Default)]
pub struct AppState {
    recovery: Arc<Mutex<crate::recovery::Recovery>>,
    shutdown: AtomicBool,
    remote: Arc<Remote>,
    subscriptions: Mutex<std::collections::HashMap<String, Subscription>>,
    library: Arc<Mutex<Library>>,
    import: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    stream_cache: Arc<Mutex<crate::stream::StreamCache>>,
    timeline_cache: Arc<Mutex<crate::query::TimelineCache>>,
    plugins: Arc<Mutex<crate::plugins::PluginManager>>,
    window_dock: Arc<crate::window_dock::WindowDockManager>,
    android_mirror: Arc<crate::mirror::AndroidMirrorManager>,
    capture: Arc<crate::capture::CaptureManager>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    bytes_read: usize,
    total_bytes: u64,
}

struct ImportGuard(Arc<Mutex<Option<Arc<AtomicBool>>>>);
impl Drop for ImportGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

fn begin_import(state: &AppState) -> Result<(Arc<AtomicBool>, ImportGuard)> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut active = state.import.lock().map_err(|_| "internalError")?;
    if active.is_some() {
        return Err("importBusy".into());
    }
    *active = Some(Arc::clone(&cancelled));
    Ok((cancelled, ImportGuard(Arc::clone(&state.import))))
}

fn import_file(
    path: std::path::PathBuf,
    library: Arc<Mutex<Library>>,
    remote: Arc<Remote>,
    cancelled: Arc<AtomicBool>,
    progress: Channel<ImportProgress>,
) -> Result<Option<crate::archive::Imported>> {
    let path = crate::file_open::validate(&path)?;
    let total_bytes = path.metadata().map_err(|e| e.to_string())?.len();
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut report = |bytes_read| {
        if last.elapsed() >= Duration::from_millis(50) {
            let _ = progress.send(ImportProgress {
                bytes_read,
                total_bytes,
            });
            last = Instant::now();
        }
    };
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "peekbundle" | "jsonl") {
        let bundle = if extension == "peekbundle" {
            crate::archive::open(&path, &cancelled, &mut report)?
        } else {
            crate::archive::open_jsonl(&path, &cancelled)?
        };
        let mut library = library.lock().map_err(|_| "internalError")?;
        if cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        return crate::archive::install(&mut library, &remote, bundle, false).map(Some);
    }
    let session = storage::open(&path, &cancelled, report)?;
    let mut library = library.lock().map_err(|_| "internalError")?;
    if cancelled.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let filename = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into();
    let summary = library.insert(filename, session)?;
    Ok(Some(crate::archive::Imported {
        session_id: Some(summary.id),
        run_id: None,
    }))
}

#[tauri::command]
pub async fn open_peek(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    progress: Channel<ImportProgress>,
) -> Result<Option<crate::archive::Imported>> {
    let (cancelled, guard) = begin_import(&state)?;
    let library = Arc::clone(&state.library);
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let Some(path) = app
            .dialog()
            .file()
            .add_filter(
                "Peek sessions and diagnostics",
                &["peek", "peekbundle", "jsonl"],
            )
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        import_file(
            path.into_path().map_err(|_| "invalidPath")?,
            library,
            remote,
            cancelled,
            progress,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn has_pending_files(files: State<'_, crate::file_open::OpenFiles>) -> Result<bool> {
    files.pending()
}

#[tauri::command]
pub async fn open_pending_file(
    state: State<'_, AppState>,
    files: State<'_, crate::file_open::OpenFiles>,
    progress: Channel<ImportProgress>,
) -> Result<Option<crate::archive::Imported>> {
    let (cancelled, guard) = begin_import(&state)?;
    let Some(path) = files.next()? else {
        return Ok(None);
    };
    let library = Arc::clone(&state.library);
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        import_file(path, library, remote, cancelled, progress)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn cancel_import(state: State<'_, AppState>, files: State<'_, crate::file_open::OpenFiles>) {
    files.clear();
    if let Ok(active) = state.import.lock()
        && let Some(active) = &*active
    {
        active.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
pub async fn list_sessions(state: State<'_, AppState>) -> Result<Vec<SessionSummary>> {
    let mut sessions = state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .summaries();
    sessions.extend(state.remote.summaries()?);
    Ok(sessions)
}

#[tauri::command]
pub fn close_session(state: State<'_, AppState>, session_id: String) -> Result<()> {
    if session_id.starts_with("live-") {
        return state.remote.close(&session_id);
    }
    let mut library = state.library.lock().map_err(|_| "internalError")?;
    library.sessions.remove(&session_id);
    library.archives.remove(&session_id);
    state
        .remote
        .diagnostics
        .lock()
        .map_err(|_| "internalError")?
        .runs
        .retain(|_, run| run.network_key.as_deref() != Some(&session_id));
    state.remote.changed();
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn query_entries(
    state: State<'_, AppState>,
    session_id: String,
    search: String,
    filter: String,
    offset: usize,
    limit: usize,
    revision: u32,
    range: Option<crate::query::TimeRange>,
    host_filter: Option<String>,
    exclude_patterns: Option<Vec<String>>,
    method_filter: Option<String>,
    status_filter: Option<String>,
    search_body: Option<bool>,
    sort_by: Option<String>,
    sort_dir: Option<String>,
    after_seq: Option<u64>,
    min_duration_ms: Option<f64>,
    biz_error_rule: Option<crate::session::BizErrorRule>,
) -> Result<QueryPage> {
    let range = range.unwrap_or_default().parse()?;
    let excludes = exclude_patterns.unwrap_or_default();
    let search_body = search_body.unwrap_or(false);
    if session_id.starts_with("live-") {
        let remote = state.remote.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            remote.query_range_with_options(
                &session_id,
                &search,
                &filter,
                offset,
                limit,
                revision,
                &range,
                crate::session::QueryOptions {
                    host_filter: host_filter.as_deref(),
                    exclude_patterns: &excludes,
                    method_filter: method_filter.as_deref(),
                    status_filter: status_filter.as_deref(),
                    search_body,
                    sort_by: sort_by.as_deref(),
                    sort_dir: sort_dir.as_deref(),
                    after_seq,
                    max_bytes: None,
                    min_duration_ms,
                    biz_error_rule: biz_error_rule.as_ref(),
                },
            )
        })
        .await
        .map_err(|_| "internalError")?;
    }
    let session = state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        Ok(session.query_with_options(
            &search,
            &filter,
            offset,
            limit,
            revision,
            &range,
            crate::session::QueryOptions {
                host_filter: host_filter.as_deref(),
                exclude_patterns: &excludes,
                method_filter: method_filter.as_deref(),
                status_filter: status_filter.as_deref(),
                search_body,
                sort_by: sort_by.as_deref(),
                sort_dir: sort_dir.as_deref(),
                after_seq,
                max_bytes: None,
                min_duration_ms,
                biz_error_rule: biz_error_rule.as_ref(),
            },
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 汇总当前会话的接口聚合统计（调用次数、错误率、P50/P95 耗时、总流量与热点样本）。
#[tauri::command]
pub async fn query_endpoint_stats(
    state: State<'_, AppState>,
    session_id: String,
    range: Option<crate::query::TimeRange>,
    after_seq: Option<u64>,
    biz_error_rule: Option<crate::session::BizErrorRule>,
) -> Result<crate::session::EndpointStatsReport> {
    let range = range.unwrap_or_default().parse()?;
    if session_id.starts_with("live-") {
        let remote = state.remote.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            remote.endpoint_stats(&session_id, &range, after_seq, biz_error_rule.as_ref())
        })
        .await
        .map_err(|_| "internalError")?;
    }
    let session = state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        Ok(session.endpoint_stats(None, &range, after_seq, biz_error_rule.as_ref()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 导出/归档前批量补拉在线设备尚未加载的小正文（默认上限 256 KiB、单批 60 个）。
#[tauri::command]
pub async fn prefetch_remote_bodies(
    state: State<'_, AppState>,
    session_id: String,
    max_bytes: Option<u64>,
    max_count: Option<usize>,
) -> Result<crate::remote::server::PrefetchBodiesReport> {
    if !session_id.starts_with("live-") {
        return Ok(crate::remote::server::PrefetchBodiesReport {
            total_candidates: 0,
            fetched: 0,
            failed: 0,
        });
    }
    state
        .remote
        .prefetch_remote_bodies(
            session_id,
            max_bytes.unwrap_or(256 * 1024),
            max_count.unwrap_or(60),
        )
        .await
}

/// 切换抓包请求的固定（Pinned）状态，支持实时会话与已打开离线会话。
#[tauri::command]
pub fn toggle_entry_pin(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
) -> Result<bool> {
    if session_id.starts_with("live-") {
        return state.remote.toggle_pin(&session_id, &entry_id);
    }
    let pinned = state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .toggle_pin(&session_id, &entry_id)?;
    state.remote.changed();
    Ok(pinned)
}

/// 通过明确文件路径导入（供窗口拖放文件直开使用）。
#[tauri::command]
pub async fn open_file_path(
    state: State<'_, AppState>,
    path: String,
    progress: Channel<ImportProgress>,
) -> Result<Option<crate::archive::Imported>> {
    let (cancelled, guard) = begin_import(&state)?;
    let library = Arc::clone(&state.library);
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        import_file(
            std::path::PathBuf::from(path),
            library,
            remote,
            cancelled,
            progress,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_entry_metadata(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
) -> Result<String> {
    let raw = if session_id.starts_with("live-") {
        state.remote.entry(&session_id, &entry_id)?
    } else {
        state
            .library
            .lock()
            .map_err(|_| "internalError")?
            .get(&session_id)?
            .entry(&entry_id)
            .ok_or("entryNotFound")?
            .raw
            .clone()
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        for side in ["request", "response"] {
            if let Some(object) = value[side].as_object_mut() {
                object.remove("body");
            }
        }
        serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_body(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
    side: String,
) -> Result<BodyView> {
    if !matches!(side.as_str(), "request" | "response") {
        return Err("invalidSide".into());
    }
    if session_id.starts_with("live-") {
        return state.remote.body(session_id, entry_id, side).await;
    }
    let session = state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let entry = session.entry(&entry_id).ok_or("entryNotFound")?;
        let value: Value = serde_json::from_str(&entry.raw).map_err(|e| e.to_string())?;
        body::view(&value[&side]["body"])
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_peek(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    include_spill: Option<bool>,
) -> Result<bool> {
    let session = if session_id.starts_with("live-") {
        state
            .remote
            .export_with_options(&session_id, include_spill.unwrap_or(true))?
    } else {
        state
            .library
            .lock()
            .map_err(|_| "internalError")?
            .get(&session_id)?
    };
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = app
            .dialog()
            .file()
            .add_filter("Peek session", &["peek"])
            .set_file_name("session.peek")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path.into_path().map_err(|_| "invalidPath")?;
        if path.extension().is_none() {
            path.set_extension("peek");
        }
        storage::save(&path, &session)?;
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

struct Subscription {
    cancel: tokio_util::sync::CancellationToken,
    ack: tokio::sync::mpsc::Sender<()>,
    awaiting: Arc<std::sync::atomic::AtomicU64>,
}
#[derive(Clone, Serialize)]
pub struct RemoteUpdate {
    revision: u64,
}

#[tauri::command]
pub async fn local_addresses() -> Result<Vec<String>> {
    tauri::async_runtime::spawn_blocking(crate::remote::addresses::local_addresses)
        .await
        .map_err(|_| "internalError")?
}

#[tauri::command]
pub async fn remote_snapshot(
    state: State<'_, AppState>,
) -> Result<crate::remote::server::RemoteSnapshot> {
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || remote.snapshot())
        .await
        .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn start_listener(
    state: State<'_, AppState>,
    host: String,
    port: u16,
    advertise: bool,
) -> Result<crate::remote::server::RemoteSnapshot> {
    state.remote.start(host, port, advertise).await
}
#[tauri::command]
pub async fn stop_listener(state: State<'_, AppState>) -> Result<()> {
    state.remote.stop().await
}
#[tauri::command]
pub async fn issue_pairing_code(
    state: State<'_, AppState>,
    diagnostics: bool,
) -> Result<crate::remote::server::RemoteSnapshot> {
    state.remote.issue_code(diagnostics).await
}
#[tauri::command]
pub async fn revoke_device(
    state: State<'_, AppState>,
    device_id: String,
    diagnostics: Option<bool>,
) -> Result<()> {
    state.remote.revoke(device_id, diagnostics).await
}

#[tauri::command]
pub fn subscribe_remote(
    state: State<'_, AppState>,
    subscription_id: String,
    updates: Channel<RemoteUpdate>,
) -> Result<()> {
    if uuid::Uuid::parse_str(&subscription_id).is_err() {
        return Err("invalidSubscription".into());
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    let (ack, mut acked) = tokio::sync::mpsc::channel(1);
    let awaiting = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    {
        let mut subscriptions = state.subscriptions.lock().map_err(|_| "internalError")?;
        for (_, old) in subscriptions.drain() {
            old.cancel.cancel();
        }
        subscriptions.insert(
            subscription_id,
            Subscription {
                cancel: cancel.clone(),
                ack,
                awaiting: awaiting.clone(),
            },
        );
    }
    let mut changes = state.remote.changes.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            let revision = *changes.borrow_and_update();
            awaiting.store(revision, Ordering::Release);
            if updates.send(RemoteUpdate { revision }).is_err() {
                break;
            }
            tokio::select! {_=cancel.cancelled()=>break,value=acked.recv()=>if value.is_none(){break;}}
            tokio::select! {_=cancel.cancelled()=>break,result=changes.changed()=>if result.is_err(){break;}}
            tokio::select! {_=cancel.cancelled()=>break,_=tokio::time::sleep(Duration::from_millis(50))=>{}}
        }
    });
    Ok(())
}
#[tauri::command]
pub fn acknowledge_remote(
    state: State<'_, AppState>,
    subscription_id: String,
    revision: u64,
) -> Result<()> {
    if let Some(subscription) = state
        .subscriptions
        .lock()
        .map_err(|_| "internalError")?
        .get(&subscription_id)
        && subscription
            .awaiting
            .compare_exchange(revision, u64::MAX, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let _ = subscription.ack.try_send(());
    }
    Ok(())
}
#[tauri::command]
pub fn unsubscribe_remote(state: State<'_, AppState>, subscription_id: String) -> Result<()> {
    if let Some(subscription) = state
        .subscriptions
        .lock()
        .map_err(|_| "internalError")?
        .remove(&subscription_id)
    {
        subscription.cancel.cancel();
    }
    Ok(())
}
#[tauri::command]
pub async fn get_entry_info(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
) -> Result<crate::protocol::session::EntryRow> {
    if session_id.starts_with("live-") {
        return state.remote.entry_info(&session_id, &entry_id);
    }
    Ok(state
        .library
        .lock()
        .map_err(|_| "internalError")?
        .get(&session_id)?
        .entry(&entry_id)
        .ok_or("entryNotFound")?
        .row
        .clone())
}
#[tauri::command]
// IPC keeps each query option explicit, matching the network query command.
#[allow(clippy::too_many_arguments)]
pub async fn query_diagnostics(
    state: State<'_, AppState>,
    run_id: String,
    search: String,
    level: String,
    exceptions: bool,
    offset: usize,
    limit: usize,
    revision: u32,
) -> Result<crate::remote::diagnostics::DiagnosticPage> {
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        remote.diagnostic_query(
            &run_id, &search, &level, exceptions, offset, limit, revision,
        )
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub fn get_diagnostic(
    state: State<'_, AppState>,
    run_id: String,
    event_id: String,
) -> Result<String> {
    Ok(state
        .remote
        .diagnostic_detail(&run_id, &event_id)?
        .to_string())
}
#[tauri::command]
pub fn close_diagnostic(state: State<'_, AppState>, run_id: String) -> Result<()> {
    state.remote.close_diagnostic(&run_id)
}

#[tauri::command]
pub async fn review_diagnostics(
    state: State<'_, AppState>,
    run_id: String,
    query: crate::query::ReviewQuery,
) -> Result<crate::query::ReviewPage> {
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || remote.review_diagnostics(&run_id, &query))
        .await
        .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn query_timeline(
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::query::ReviewQuery,
) -> Result<crate::query::TimelinePage> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let timeline_cache = state.timeline_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let offline = match &scope {
            crate::query::Scope::Network { id } if !id.starts_with("live-") => {
                let session = library.lock().map_err(|_| "internalError")?.get(id)?;
                Some((
                    session.entries.len() as u64,
                    session.entries.iter().map(|e| e.row.clone()).collect(),
                ))
            }
            _ => None,
        };
        let mut cache = timeline_cache.lock().map_err(|_| "internalError")?;
        remote.timeline_cached(&mut cache, &scope, offline, &query)
    })
    .await
    .map_err(|_| "internalError")?
}

/// 解析作用域并从两级流式缓存中构建或命中排好序的日志流快照。
fn build_stream_snapshot(
    remote: &Remote,
    library: &Mutex<Library>,
    stream_cache: &Mutex<crate::stream::StreamCache>,
    scope: &crate::query::Scope,
    query: &crate::stream::StreamQuery,
) -> Result<Arc<crate::stream::StreamSnapshot>> {
    let (net_version, network) = match scope {
        crate::query::Scope::Network { id } if id.starts_with("live-") => {
            remote.network_entries(id)?
        }
        crate::query::Scope::Network { id } => {
            let session = library.lock().map_err(|_| "internalError")?.get(id)?;
            (session.entries.len() as u64, session.entries.clone())
        }
        crate::query::Scope::Diagnostic { .. } => (0, Vec::new()),
    };
    let (diag_version, diagnostics) = remote.diagnostic_raw_items(scope)?;
    let version_stamp = format!("{net_version}|{diag_version}");
    let mut cache = stream_cache.lock().map_err(|_| "internalError")?;
    cache.build_snapshot(scope, version_stamp, &network, &diagnostics, query)
}

#[tauri::command]
pub async fn query_stream(
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::stream::StreamQuery,
) -> Result<crate::stream::StreamPage> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let stream_cache = state.stream_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = build_stream_snapshot(&remote, &library, &stream_cache, &scope, &query)?;
        Ok(snapshot.slice(query.line_offset, query.line_limit, query.revision))
    })
    .await
    .map_err(|_| "internalError")?
}

/// 在保留上下文的定位模式下，返回日志流中全部匹配关键词的行号。
#[tauri::command]
pub async fn find_stream_matches(
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::stream::StreamQuery,
) -> Result<crate::stream::StreamMatches> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let stream_cache = state.stream_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = build_stream_snapshot(&remote, &library, &stream_cache, &scope, &query)?;
        Ok(snapshot.find_matches(&query.search))
    })
    .await
    .map_err(|_| "internalError")?
}

/// 按网络请求 ID 定位该条目在日志流中的首行行号（供网络列表跨 Tab 跳转使用）。
#[tauri::command]
pub async fn locate_stream_entry(
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::stream::StreamQuery,
    entry_id: String,
    preferred_kind: Option<String>,
) -> Result<Option<usize>> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let stream_cache = state.stream_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = build_stream_snapshot(&remote, &library, &stream_cache, &scope, &query)?;
        Ok(snapshot.locate_entry(&entry_id, preferred_kind.as_deref()))
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub async fn copy_stream_block(
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::stream::StreamQuery,
    block_id: String,
) -> Result<String> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let stream_cache = state.stream_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = build_stream_snapshot(&remote, &library, &stream_cache, &scope, &query)?;
        let text = snapshot.block_text(&block_id)?;
        if text.len() > 1024 * 1024 {
            return Err("selectionTooLarge".into());
        }
        Ok(text)
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub async fn export_stream_text(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    query: crate::stream::StreamQuery,
) -> Result<bool> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    let stream_cache = state.stream_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = build_stream_snapshot(&remote, &library, &stream_cache, &scope, &query)?;
        let Some(path) = app
            .dialog()
            .file()
            .add_filter("Console log", &["log", "txt"])
            .set_file_name("console-stream.log")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path.into_path().map_err(|_| "invalidPath")?;
        if path.extension().is_none() {
            path.set_extension("log");
        }
        storage::save_stream(&path, &snapshot)?;
        Ok(true)
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub async fn copy_diagnostics(
    state: State<'_, AppState>,
    selection: Vec<crate::query::DiagnosticRef>,
    kind: String,
) -> Result<String> {
    let records = state.remote.selected_diagnostics(&selection)?;
    tauri::async_runtime::spawn_blocking(move || crate::query::copy_diagnostics(&records, &kind))
        .await
        .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn export_diagnostics(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    selection: Vec<crate::query::DiagnosticRef>,
) -> Result<bool> {
    let records = state.remote.selected_diagnostics(&selection)?;
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = app
            .dialog()
            .file()
            .add_filter("Diagnostic events", &["jsonl"])
            .set_file_name("diagnostics.jsonl")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path.into_path().map_err(|_| "invalidPath")?;
        if path.extension().is_none() {
            path.set_extension("jsonl");
        }
        storage::save_diagnostics(&path, &records)?;
        Ok(true)
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub fn write_clipboard(app: tauri::AppHandle, text: String) -> Result<()> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    if text.len() > 1024 * 1024 {
        return Err("selectionTooLarge".into());
    }
    app.clipboard()
        .write_text(text)
        .map_err(|_| "clipboardUnavailable".into())
}

#[tauri::command]
pub async fn save_bundle(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: crate::query::Scope,
) -> Result<bool> {
    let remote = state.remote.clone();
    let library = state.library.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bundle = crate::archive::capture(
            &*library.lock().map_err(|_| "internalError")?,
            &remote,
            Some(&scope),
        )?;
        let Some(path) = app
            .dialog()
            .file()
            .add_filter("Peek bundle", &["peekbundle"])
            .set_file_name("session.peekbundle")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path.into_path().map_err(|_| "invalidPath")?;
        if path.extension().is_none() {
            path.set_extension("peekbundle");
        }
        crate::archive::save(&path, &bundle)?;
        Ok(true)
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub async fn export_scope(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: crate::query::Scope,
    kind: String,
) -> Result<bool> {
    let extension = match kind.as_str() {
        "har" => "har",
        "jsonl" => "jsonl",
        "text" => "txt",
        _ => return Err("invalidExport".into()),
    };
    let library = state.library.clone();
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bundle = crate::archive::capture(
            &*library.lock().map_err(|_| "internalError")?,
            &remote,
            Some(&scope),
        )?;
        if kind == "har" && bundle.networks.is_empty() {
            return Err("sessionNotFound".into());
        }
        if kind != "har" && bundle.runs.is_empty() {
            return Err("diagnosticNotFound".into());
        }
        let Some(path) = app
            .dialog()
            .file()
            .add_filter("Session export", &[extension])
            .set_file_name(format!("session.{extension}"))
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path.into_path().map_err(|_| "invalidPath")?;
        if path.extension().is_none() {
            path.set_extension(extension);
        }
        if kind == "har" {
            crate::export::har(&path, &bundle.networks[0].session)?;
        } else {
            crate::export::diagnostics(&path, &bundle, kind == "text")?;
        }
        Ok(true)
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn copy_curl(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
) -> Result<String> {
    let raw = if session_id.starts_with("live-") {
        state.remote.entry(&session_id, &entry_id)?
    } else {
        state
            .library
            .lock()
            .map_err(|_| "internalError")?
            .get(&session_id)?
            .entry(&entry_id)
            .ok_or("entryNotFound")?
            .raw
            .clone()
    };
    tauri::async_runtime::spawn_blocking(move || crate::export::curl(&raw))
        .await
        .map_err(|_| "internalError")?
}

/// 生成多种客户端代码片段（`curl` / `dio` / `fetch`）。
#[tauri::command]
pub async fn copy_snippet(
    state: State<'_, AppState>,
    session_id: String,
    entry_id: String,
    format: String,
) -> Result<String> {
    let raw = if session_id.starts_with("live-") {
        state.remote.entry(&session_id, &entry_id)?
    } else {
        state
            .library
            .lock()
            .map_err(|_| "internalError")?
            .get(&session_id)?
            .entry(&entry_id)
            .ok_or("entryNotFound")?
            .raw
            .clone()
    };
    tauri::async_runtime::spawn_blocking(move || match format.as_str() {
        "curl" => crate::export::curl(&raw),
        "dio" => crate::export::dart_dio(&raw),
        "fetch" => crate::export::fetch_js(&raw),
        _ => Err("invalidExport".into()),
    })
    .await
    .map_err(|_| "internalError")?
}

/// 在桌面端直接重放自定义/微调后的 HTTP 请求。
#[tauri::command]
pub async fn replay_request(
    request: crate::replay::ReplayRequest,
) -> Result<crate::replay::ReplayResponse> {
    crate::replay::send(request).await
}

/// 在桌面端并发/连续重复重放同一请求（Repeat Advanced），输出耗时分布与逐次明细。
#[tauri::command]
pub async fn replay_request_batch(
    request: crate::replay::ReplayBatchRequest,
) -> Result<crate::replay::ReplayBatchReport> {
    crate::replay::send_batch(request).await
}

fn persist_workspace(
    recovery: &Mutex<crate::recovery::Recovery>,
    library: &Mutex<Library>,
    remote: &Remote,
    force: bool,
) -> Result<()> {
    let mut store = recovery.lock().map_err(|_| "internalError")?;
    let result = (|| {
        let prepared = {
            let library = library.lock().map_err(|_| "internalError")?;
            store.prepare_workspace(&library, remote, force)?
        };
        store.commit_workspace(prepared)
    })();
    if let Err(error) = &result {
        store.status.error = Some(error.clone());
    }
    result
}
pub fn start_recovery(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use tauri::Manager;
    let directory = app.path().app_data_dir()?.join("recovery");
    let state = app.state::<AppState>();
    let recovery = state.recovery.clone();
    let library = state.library.clone();
    let remote = state.remote.clone();
    tauri::async_runtime::spawn(async move {
        let init = recovery.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let loaded = crate::recovery::Recovery::load(directory);
            if let Ok(mut state) = init.lock() {
                match loaded {
                    Ok(loaded) => *state = loaded,
                    Err(error) => state.status.error = Some(error),
                }
            }
        })
        .await;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let recovery = recovery.clone();
            let library = library.clone();
            let remote = remote.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                persist_workspace(&recovery, &library, &remote, false)
            })
            .await;
        }
    });
    Ok(())
}
pub fn save_before_exit(app: &tauri::AppHandle) -> bool {
    use tauri::Manager;
    let state = app.state::<AppState>();
    state.window_dock.cleanup_on_exit(app);
    state.android_mirror.cleanup_on_exit();
    state.capture.stop_blocking();
    if state.shutdown.swap(true, Ordering::SeqCst) {
        return false;
    }
    let recovery = state.recovery.clone();
    let library = state.library.clone();
    let remote = state.remote.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = tauri::async_runtime::spawn_blocking(move || {
            persist_workspace(&recovery, &library, &remote, false)
        })
        .await;
        handle.exit(0);
    });
    true
}

/// 安装更新并重启前先落盘当前工作区并停止监听，同时阻止退出钩子拦截重启流程。
pub async fn prepare_for_update_restart(app: &tauri::AppHandle) {
    use tauri::Manager;
    let state = app.state::<AppState>();
    state.shutdown.store(true, Ordering::SeqCst);
    let recovery = state.recovery.clone();
    let library = state.library.clone();
    let remote = state.remote.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        persist_workspace(&recovery, &library, &remote, false)
    })
    .await;
    let _ = state.remote.stop().await;
}

/// 当更新安装失败且应用未退出时，恢复正常退出前的自动保存流程。
pub fn revert_update_restart(app: &tauri::AppHandle) {
    use tauri::Manager;
    app.state::<AppState>()
        .shutdown
        .store(false, Ordering::SeqCst);
}
#[tauri::command]
pub async fn recovery_status(
    state: State<'_, AppState>,
) -> Result<crate::recovery::RecoveryStatus> {
    let recovery = state.recovery.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Ok(recovery.lock().map_err(|_| "internalError")?.status.clone())
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn set_recovery_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<crate::recovery::RecoveryStatus> {
    let recovery = state.recovery.clone();
    tauri::async_runtime::spawn_blocking(move || {
        recovery
            .lock()
            .map_err(|_| "internalError")?
            .set_enabled(enabled)
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn save_recovery(state: State<'_, AppState>) -> Result<crate::recovery::RecoveryStatus> {
    let recovery = state.recovery.clone();
    let library = state.library.clone();
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        persist_workspace(&recovery, &library, &remote, true)?;
        Ok(recovery.lock().map_err(|_| "internalError")?.status.clone())
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn restore_recovery(state: State<'_, AppState>) -> Result<crate::archive::Imported> {
    let recovery = state.recovery.clone();
    let library = state.library.clone();
    let remote = state.remote.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut store = recovery.lock().map_err(|_| "internalError")?;
        let result = (|| {
            let pending = store.read_pending()?;
            store.apply_pending(
                &mut *library.lock().map_err(|_| "internalError")?,
                &remote,
                pending,
            )
        })();
        if let Err(error) = &result {
            store.status.error = Some(error.clone());
        }
        result
    })
    .await
    .map_err(|_| "internalError")?
}
#[tauri::command]
pub async fn start_new_recovery(
    state: State<'_, AppState>,
) -> Result<crate::recovery::RecoveryStatus> {
    let recovery = state.recovery.clone();
    tauri::async_runtime::spawn_blocking(move || {
        recovery.lock().map_err(|_| "internalError")?.start_new()
    })
    .await
    .map_err(|_| "internalError")?
}

#[tauri::command]
pub fn app_info() -> crate::app_info::AppInfo {
    crate::app_info::info()
}

#[tauri::command]
pub fn legal_text(document: &str) -> Result<String> {
    crate::app_info::legal_text(document).map(str::to_owned)
}

#[tauri::command]
pub async fn open_project_link(app: tauri::AppHandle, link: String) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let url = crate::app_info::project_link(&link)?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "openLinkFailed".into())
}

#[tauri::command]
pub async fn check_updates(
    app: tauri::AppHandle,
    checker: State<'_, crate::updates::Checker>,
) -> Result<crate::updates::UpdateInfo> {
    checker.check(&app).await
}
#[tauri::command]
pub async fn install_update(
    app: tauri::AppHandle,
    checker: State<'_, crate::updates::Checker>,
    progress: Channel<crate::updates::UpdateProgress>,
) -> Result<()> {
    checker.install(&app, progress).await
}
#[tauri::command]
pub fn cancel_update(checker: State<'_, crate::updates::Checker>) -> Result<bool> {
    checker.cancel()
}
#[tauri::command]
pub async fn open_release_link(app: tauri::AppHandle, url: String) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    if !crate::updates::valid_release_link(&url) {
        return Err("invalidProjectLink".into());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "openLinkFailed".into())
}

/// 在应用启动时初始化堆栈还原插件管理器。
pub fn start_plugins(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use tauri::Manager;
    let base_dir = app
        .path()
        .app_config_dir()
        .or_else(|_| app.path().app_data_dir())?;
    let state = app.state::<AppState>();
    if let Ok(mut mgr) = state.plugins.lock() {
        mgr.initialize(base_dir);
    }
    Ok(())
}

/// 在应用启动时为远端配对模块注册受限配置目录（供 macOS 本地 0o600 凭据存储使用）。
pub fn start_remote(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use tauri::Manager;
    let base_dir = app
        .path()
        .app_config_dir()
        .or_else(|_| app.path().app_data_dir())?;
    crate::remote::pairing::configure_local_vault_dir(base_dir);
    Ok(())
}

/// 在应用启动时初始化扩展抓包根 CA 目录（自动加载或生成持久化根 CA 及移动描述文件）。
pub fn start_capture(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use tauri::Manager;
    let base_dir = app
        .path()
        .app_data_dir()
        .or_else(|_| app.path().app_config_dir())?;
    let ca_dir = base_dir.join("capture-ca");
    let state = app.state::<AppState>();
    let _ = state.capture.init_storage(ca_dir);
    Ok(())
}

/// 导出的插件文本与一键安装链接载体。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedPluginBundle {
    pub json: String,
    pub link: String,
}

#[tauri::command]
pub fn list_plugins(state: State<'_, AppState>) -> Result<crate::plugins::PluginListSnapshot> {
    let mgr = state.plugins.lock().map_err(|_| "internalError")?;
    Ok(mgr.list())
}

#[tauri::command]
pub fn upsert_plugin(
    state: State<'_, AppState>,
    plugin: crate::plugins::SymbolicatorPlugin,
    keep_existing_secret: Option<bool>,
    set_as_default: Option<bool>,
) -> Result<crate::plugins::PluginListSnapshot> {
    let mut mgr = state.plugins.lock().map_err(|_| "internalError")?;
    mgr.upsert(
        plugin,
        keep_existing_secret.unwrap_or(true),
        set_as_default.unwrap_or(false),
    )
}

#[tauri::command]
pub fn remove_plugin(
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<crate::plugins::PluginListSnapshot> {
    let mut mgr = state.plugins.lock().map_err(|_| "internalError")?;
    mgr.remove(&plugin_id)
}

#[tauri::command]
pub fn set_plugin_enabled(
    state: State<'_, AppState>,
    plugin_id: String,
    enabled: bool,
) -> Result<crate::plugins::PluginListSnapshot> {
    let mut mgr = state.plugins.lock().map_err(|_| "internalError")?;
    mgr.set_enabled(&plugin_id, enabled)
}

#[tauri::command]
pub fn set_default_plugin(
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<crate::plugins::PluginListSnapshot> {
    let mut mgr = state.plugins.lock().map_err(|_| "internalError")?;
    mgr.set_default(&plugin_id)
}

#[tauri::command]
pub fn parse_plugin_input(raw_text: String) -> Result<crate::plugins::ParsedPluginPreview> {
    crate::plugins::parse_plugin_package(&raw_text)
}

#[tauri::command]
pub fn parse_plugin_file_path(path: String) -> Result<crate::plugins::ParsedPluginPreview> {
    crate::plugins::parse_plugin_file(std::path::Path::new(&path))
}

#[tauri::command]
pub async fn fetch_plugin_from_url(
    url: String,
    token: Option<String>,
) -> Result<crate::plugins::ParsedPluginPreview> {
    crate::plugins::fetch_plugin_from_url(&url, token.as_deref()).await
}

#[tauri::command]
pub async fn pick_plugin_file(
    app: tauri::AppHandle,
) -> Result<Option<crate::plugins::ParsedPluginPreview>> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("Peek Plugin", &["json", "peekplugin"])
            .blocking_pick_file()
            .and_then(|f| f.into_path().ok())
    })
    .await
    .map_err(|_| "internalError")?;
    let Some(path) = picked else {
        return Ok(None);
    };
    crate::plugins::parse_plugin_file(&path).map(Some)
}

#[tauri::command]
pub async fn pick_symbols_directory(app: tauri::AppHandle) -> Result<Option<String>> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|_| "internalError")?;
    Ok(picked)
}

#[tauri::command]
pub fn export_plugin_config(
    state: State<'_, AppState>,
    plugin_id: String,
    include_secrets: Option<bool>,
) -> Result<ExportedPluginBundle> {
    let plugin = {
        let mgr = state.plugins.lock().map_err(|_| "internalError")?;
        mgr.find_plugin(&plugin_id)
            .ok_or_else(|| "未找到指定插件".to_string())?
    };
    let (json, link) =
        crate::plugins::export_plugin_bundle(&plugin, include_secrets.unwrap_or(false))?;
    Ok(ExportedPluginBundle { json, link })
}

#[tauri::command]
pub async fn save_plugin_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    include_secrets: Option<bool>,
) -> Result<bool> {
    let (filename, content) = {
        let mgr = state.plugins.lock().map_err(|_| "internalError")?;
        let plugin = mgr
            .find_plugin(&plugin_id)
            .ok_or_else(|| "未找到指定插件".to_string())?;
        let (json, _) =
            crate::plugins::export_plugin_bundle(&plugin, include_secrets.unwrap_or(false))?;
        (format!("{}.peekplugin.json", plugin.id), json)
    };
    let target = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_file_name(&filename)
            .add_filter("Peek Plugin", &["json", "peekplugin"])
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
    })
    .await
    .map_err(|_| "internalError")?;
    let Some(path) = target else {
        return Ok(false);
    };
    std::fs::write(&path, content.as_bytes()).map_err(|e| format!("保存插件文件失败: {e}"))?;
    Ok(true)
}

#[tauri::command]
pub async fn test_symbolicator_plugin(
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<crate::plugins::PluginTestResult> {
    let plugin = {
        let mgr = state.plugins.lock().map_err(|_| "internalError")?;
        mgr.find_plugin(&plugin_id)
            .ok_or_else(|| "未找到指定插件".to_string())?
    };
    Ok(crate::plugins::test_plugin(&plugin).await)
}

#[tauri::command]
pub async fn symbolicate_stack(
    state: State<'_, AppState>,
    request: crate::plugins::SymbolicateRequest,
) -> Result<crate::plugins::SymbolicateResponse> {
    let (plugin, key, cached) = {
        let mgr = state.plugins.lock().map_err(|_| "internalError")?;
        let plugin = mgr.resolve_plugin(request.plugin_id.as_deref())?;
        let key = crate::plugins::cache_key(&plugin, &request);
        let cached = if request.force_refresh {
            None
        } else {
            mgr.get_cached(&key)
        };
        (plugin, key, cached)
    };

    if let Some(hit) = cached {
        return Ok(hit);
    }

    let response = crate::plugins::execute_symbolicate(&plugin, &request).await;
    if response.ok
        && let Ok(mut mgr) = state.plugins.lock()
    {
        mgr.put_cached(key, response.clone());
    }
    Ok(response)
}

#[tauri::command]
pub fn clear_symbolicate_cache(state: State<'_, AppState>) -> Result<()> {
    let mut mgr = state.plugins.lock().map_err(|_| "internalError")?;
    mgr.clear_cache();
    Ok(())
}

/// 响应主窗口移动、缩放与聚焦事件，驱动外部托管窗口实时同步。
pub fn handle_main_window_event(app: &tauri::AppHandle, event: &tauri::WindowEvent) {
    use tauri::Manager;
    app.state::<AppState>()
        .window_dock
        .on_main_window_event(app, event);
}

#[tauri::command]
pub fn list_external_windows(
    state: State<'_, AppState>,
) -> crate::window_dock::WindowDockListResponse {
    state.window_dock.list_windows()
}

#[tauri::command]
pub fn request_window_dock_permission(state: State<'_, AppState>) -> Result<bool> {
    state.window_dock.request_permission()
}

#[tauri::command]
pub fn attach_external_window(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    window_id: String,
    mode: crate::window_dock::WindowDockMode,
) -> Result<crate::window_dock::WindowDockStatus> {
    state.window_dock.attach(&app, window_id, mode)
}

#[tauri::command]
pub fn sync_external_window(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mode: crate::window_dock::WindowDockMode,
    raise_target: Option<bool>,
) -> Result<crate::window_dock::WindowDockStatus> {
    state
        .window_dock
        .sync(&app, mode, raise_target.unwrap_or(false))
}

#[tauri::command]
pub fn detach_external_window(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    restore_bounds: Option<bool>,
) -> Result<crate::window_dock::WindowDockStatus> {
    state
        .window_dock
        .detach(&app, restore_bounds.unwrap_or(true))
}

#[tauri::command]
pub fn window_dock_status(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> crate::window_dock::WindowDockStatus {
    state.window_dock.status(&app)
}

#[tauri::command]
pub fn list_android_devices(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    custom_port: Option<u16>,
) -> crate::mirror::AndroidMirrorEnvironment {
    state.android_mirror.list_devices(&app, custom_port)
}

#[tauri::command]
pub async fn prepare_android_mirror_env(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    custom_port: Option<u16>,
    progress: Channel<crate::mirror::AndroidMirrorSetupProgress>,
) -> Result<crate::mirror::AndroidMirrorEnvironment> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.prepare_environment(&app, custom_port, move |item| {
        let _ = progress.send(item);
    })
    .await
}

#[tauri::command]
pub async fn start_android_mirror(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
    max_size: Option<u32>,
    max_fps: Option<u32>,
    bit_rate: Option<u32>,
) -> Result<crate::mirror::AndroidMirrorSession> {
    let mgr = Arc::clone(&state.android_mirror);
    let wireless = crate::mirror::is_wireless_serial(serial.trim());
    let default_size = if wireless { 960 } else { 1080 };
    let default_fps = if wireless { 30 } else { 60 };
    let default_bitrate = if wireless { 2_500_000 } else { 4_000_000 };
    mgr.start(
        &app,
        serial,
        adb_port,
        max_size.unwrap_or(default_size),
        max_fps.unwrap_or(default_fps),
        bit_rate.unwrap_or(default_bitrate),
    )
    .await
}

#[tauri::command]
pub async fn stop_android_mirror(state: State<'_, AppState>) -> Result<()> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.stop().await;
    Ok(())
}

#[tauri::command]
pub async fn start_android_wireless_qr(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    custom_port: Option<u16>,
    progress: Channel<crate::mirror::WirelessQrProgress>,
) -> Result<crate::mirror::WirelessQrSession> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.start_wireless_qr_pairing(&app, custom_port, move |evt| {
        let _ = progress.send(evt);
    })
    .await
}

#[tauri::command]
pub fn stop_android_wireless_qr(state: State<'_, AppState>) -> Result<()> {
    state.android_mirror.stop_wireless_qr_pairing();
    Ok(())
}

#[tauri::command]
pub async fn pair_android_wireless(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    pairing_endpoint: String,
    pairing_code: String,
    connect_endpoint: Option<String>,
    custom_port: Option<u16>,
) -> Result<crate::mirror::WirelessActionResult> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.pair_wireless_with_code(
        &app,
        pairing_endpoint,
        pairing_code,
        connect_endpoint,
        custom_port,
    )
    .await
}

#[tauri::command]
pub async fn connect_android_wireless(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    endpoint: String,
    custom_port: Option<u16>,
) -> Result<crate::mirror::WirelessActionResult> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.connect_wireless_endpoint(&app, endpoint, custom_port)
        .await
}

#[tauri::command]
pub async fn disconnect_android_wireless(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    device_port: Option<u16>,
    custom_port: Option<u16>,
) -> Result<crate::mirror::AndroidMirrorEnvironment> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.disconnect_wireless_device(&app, serial, device_port, custom_port)
        .await
}

#[tauri::command]
pub async fn switch_android_usb_to_wireless(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
    custom_port: Option<u16>,
    tcp_port: Option<u16>,
) -> Result<crate::mirror::WirelessActionResult> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.switch_usb_to_wireless(
        &app,
        serial,
        adb_port,
        custom_port,
        tcp_port.unwrap_or(5555),
    )
    .await
}

#[tauri::command]
pub async fn discover_android_wireless_services(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    custom_port: Option<u16>,
) -> Result<Vec<crate::mirror::WirelessMdnsDevice>> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.discover_wireless_services(&app, custom_port).await
}

#[tauri::command]
pub async fn restart_android_adb_server(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    custom_port: Option<u16>,
) -> Result<crate::mirror::AndroidMirrorEnvironment> {
    let mgr = Arc::clone(&state.android_mirror);
    mgr.restart_adb_server(&app, custom_port).await
}

#[tauri::command]
pub fn open_local_network_settings() -> Result<bool> {
    crate::mirror::open_local_network_settings()
}

#[tauri::command]
pub fn default_android_screenshot_dir(app: tauri::AppHandle) -> Result<String> {
    crate::mirror::default_screenshot_dir(&app).map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn pick_directory(
    app: tauri::AppHandle,
    title: Option<String>,
    default_path: Option<String>,
) -> Result<Option<String>> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut builder = app.dialog().file();
        if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
            builder = builder.set_title(&t);
        }
        if let Some(dir) = default_path.filter(|s| !s.trim().is_empty()) {
            let p = std::path::PathBuf::from(dir);
            if p.is_dir() {
                builder = builder.set_directory(p);
            }
        }
        builder
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|_| "internalError")?;
    Ok(picked)
}

#[tauri::command]
pub async fn save_android_screenshot(
    app: tauri::AppHandle,
    png_base64: String,
    device_name: Option<String>,
    directory: Option<String>,
) -> Result<crate::mirror::SavedScreenshotInfo> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::mirror::save_screenshot_base64(
            &app,
            &png_base64,
            device_name.as_deref(),
            directory.as_deref(),
        )
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn reveal_path_in_folder(app: tauri::AppHandle, path: String) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let target = std::path::PathBuf::from(path.trim());
    if !target.exists() {
        return Err("目标路径不存在".into());
    }
    if target.is_dir() {
        app.opener()
            .open_path(target.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| format!("无法打开目录: {e}"))
    } else {
        app.opener()
            .reveal_item_in_dir(&target)
            .map_err(|e| format!("无法定位文件: {e}"))
    }
}

// =============================================================================
// 扩展网络抓包（桌面多协议代理 + Android / iOS 多方案控制）
// =============================================================================

#[tauri::command]
pub async fn capture_snapshot(
    state: State<'_, AppState>,
) -> Result<crate::capture::CaptureSnapshot> {
    state.capture.snapshot().await
}

#[tauri::command]
pub async fn start_capture_proxy(
    state: State<'_, AppState>,
    config: crate::capture::CaptureStartConfig,
) -> Result<crate::capture::CaptureSnapshot> {
    state.capture.start(Arc::clone(&state.remote), config).await
}

#[tauri::command]
pub async fn stop_capture_proxy(
    state: State<'_, AppState>,
) -> Result<crate::capture::CaptureSnapshot> {
    state.capture.stop().await;
    state.capture.snapshot().await
}

#[tauri::command]
pub async fn update_capture_rules(
    state: State<'_, AppState>,
    rules: crate::capture::CaptureRuntimeRules,
) -> Result<crate::capture::CaptureSnapshot> {
    state.capture.update_rules(rules)?;
    state.capture.snapshot().await
}

#[tauri::command]
pub async fn regenerate_capture_ca(
    state: State<'_, AppState>,
) -> Result<crate::capture::CaptureSnapshot> {
    let mgr = Arc::clone(&state.capture);
    tauri::async_runtime::spawn_blocking(move || mgr.regenerate_ca())
        .await
        .map_err(|_| "internalError".to_string())??;
    state.capture.snapshot().await
}

#[tauri::command]
pub async fn export_capture_ca(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    format: String,
) -> Result<Option<String>> {
    let ca = state.capture.ensure_ca()?;
    let info = ca.info()?;
    let (default_name, ext) = match format.as_str() {
        "cer" | "crt" | "der" => ("peek-root-ca.cer".to_owned(), "cer"),
        "mobileconfig" => ("peek-root-ca.mobileconfig".to_owned(), "mobileconfig"),
        "android" | "0" => (info.android_system_filename.clone(), "0"),
        _ => ("peek-root-ca.pem".to_owned(), "pem"),
    };
    let fmt = format.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_file_name(&default_name)
            .add_filter("CA Certificate", &[ext])
            .blocking_save_file()
        else {
            return Ok(None);
        };
        let dest = path.into_path().map_err(|_| "invalidPath".to_string())?;
        let written = ca.export_to(&dest, &fmt)?;
        Ok(Some(written.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn capture_mobile_guides(
    state: State<'_, AppState>,
    preferred_host: Option<String>,
) -> Result<crate::capture::MobileCaptureGuides> {
    state.capture.mobile_guides(preferred_host.as_deref()).await
}

#[tauri::command]
pub async fn inspect_android_capture(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
) -> Result<crate::capture::AndroidCaptureDeviceStatus> {
    let snap = state.capture.snapshot().await?;
    let ca_info = snap.ca.ok_or("CA 尚未初始化")?;
    let proxy_port = snap.port;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::inspect_android_device(
            Some(&app),
            &serial,
            adb_port,
            proxy_port,
            &ca_info,
        )
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn enable_android_usb_proxy(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
) -> Result<crate::capture::MobileActionResult> {
    let snap = state.capture.snapshot().await?;
    let proxy_port = snap.port;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::enable_android_usb_proxy(Some(&app), &serial, adb_port, proxy_port)
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn disable_android_usb_proxy(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
) -> Result<crate::capture::MobileActionResult> {
    let snap = state.capture.snapshot().await?;
    let proxy_port = snap.port;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::disable_android_usb_proxy(Some(&app), &serial, adb_port, proxy_port)
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn toggle_android_vpn_tunnel(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
    enable: bool,
) -> Result<crate::capture::MobileActionResult> {
    let snap = state.capture.snapshot().await?;
    let proxy_port = snap.port;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::toggle_android_vpn_tunnel(
            Some(&app),
            &serial,
            adb_port,
            proxy_port,
            enable,
        )
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn install_android_root_ca(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
) -> Result<crate::capture::MobileActionResult> {
    let ca_info = state.capture.ca_info()?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::install_android_root_ca(Some(&app), &serial, adb_port, &ca_info)
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn uninstall_android_root_ca(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    serial: String,
    adb_port: Option<u16>,
) -> Result<crate::capture::MobileActionResult> {
    let ca_info = state.capture.ca_info()?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::uninstall_android_root_ca(Some(&app), &serial, adb_port, &ca_info)
    })
    .await
    .map_err(|_| "internalError".to_string())?
}

#[tauri::command]
pub async fn inspect_ios_capture() -> Result<crate::capture::IosCaptureEnvironment> {
    tauri::async_runtime::spawn_blocking(crate::capture::mobile::inspect_ios_environment)
        .await
        .map_err(|_| "internalError".to_string())
}

#[tauri::command]
pub async fn install_ios_simulator_ca(
    state: State<'_, AppState>,
    udid: String,
) -> Result<crate::capture::MobileActionResult> {
    let ca_info = state.capture.ca_info()?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::capture::mobile::install_ios_simulator_ca(&udid, &ca_info)
    })
    .await
    .map_err(|_| "internalError".to_string())?
}
