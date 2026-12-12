//! Socket relay client, same behaviour as the Node relay (reque-relay/src/index.ts) plus the 2026 events
//! (`relay-replaced`, `relay-sign-out`, `printer-moved`): see requeue-mvp/server/socket.ts.
use super::store::{RelayConfig, Store};
use super::{CoreError, CoreResult, ErrorKind};
use crate::engine::dispatch::{check_printers, dispatch_job, queue_key, status_after_job, IpCache, PrintQueues, StationHealth};
use crate::engine::model::{PrinterState, RelayPrintJob, WatchedPrinter};
use crate::engine::scanner::scan_subnet_for_printers;
use futures_util::FutureExt;
use rust_socketio::asynchronous::{Client, ClientBuilder, ReconnectSettings};
use rust_socketio::{Event, Payload};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayStatus {
    /// Not started (before sign-in, or after `stop`).
    Stopped,
    Connecting,
    Online,
    Offline(String),
    /// Another computer took over this branch's printing. We stopped and will not reconnect.
    Replaced,
    /// The server revoked this relay (signed out elsewhere) or its token is no longer valid. Sign in again.
    SignedOut,
}

impl RelayStatus {
    fn is_final(&self) -> bool {
        matches!(self, Self::Replaced | Self::SignedOut)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSummary {
    pub job_id: String,
    pub station_id: String,
    pub station_name: String,
    /// First 8 characters of the order id (what the Node relay logs).
    pub order_ref: String,
    pub success: bool,
    pub error: Option<String>,
    pub at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayState {
    pub status: RelayStatus,
    pub last_job: Option<JobSummary>,
    /// stationId -> latest reported state.
    pub printers: BTreeMap<String, PrinterState>,
    /// Active stations from the latest `printer-health-request`; empty until the first one arrives.
    pub stations: Vec<WatchedPrinter>,
}

impl RelayState {
    fn initial(status: RelayStatus) -> Self {
        Self { status, last_job: None, printers: BTreeMap::new(), stations: Vec::new() }
    }
}

// ---- payload shapes (pure, unit-tested) ----

pub fn ack_payload(job: &RelayPrintJob, success: bool, error: Option<&str>) -> Value {
    let mut v = json!({ "jobId": job.job_id, "stationId": job.station_id, "status": if success { "success" } else { "failed" } });
    if let Some(e) = error {
        v["error"] = json!(e);
    }
    v
}

pub fn status_payload(states: &[(String, PrinterState)]) -> Value {
    json!({ "statuses": states.iter().map(|(id, s)| json!({ "stationId": id, "state": s })).collect::<Vec<_>>() })
}

pub fn parse_jobs(v: &Value) -> Vec<RelayPrintJob> {
    v.as_array().map(|a| a.iter().filter_map(|j| serde_json::from_value(j.clone()).ok()).collect()).unwrap_or_default()
}

pub fn parse_watched(v: &Value) -> Vec<WatchedPrinter> {
    v.as_array().map(|a| a.iter().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect()).unwrap_or_default()
}

/// How a `connect_error` message from the server is handled: revoked or invalid token never recovers by retrying.
pub fn is_permanent_auth_failure(msg: &str) -> bool {
    msg.contains("signed out") || msg.contains("Invalid authentication token")
}

fn first_json(p: Payload) -> Option<Value> {
    match p {
        Payload::Text(mut v) if !v.is_empty() => Some(v.swap_remove(0)),
        _ => None,
    }
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---- running relay ----

enum Control {
    Final(RelayStatus),
    Retry(String),
}

struct Ctx {
    branch_id: String,
    state: Arc<watch::Sender<RelayState>>,
    client: Mutex<Option<Client>>,
    cache: Mutex<IpCache>,
    queues: PrintQueues,
    watched: Mutex<Vec<WatchedPrinter>>,
    lanes: Mutex<HashMap<String, mpsc::UnboundedSender<RelayPrintJob>>>,
    control: mpsc::UnboundedSender<Control>,
}

impl Ctx {
    /// A final status (Replaced / SignedOut) is never overwritten.
    fn set_status(&self, s: RelayStatus) {
        self.state.send_modify(|st| {
            if !st.status.is_final() {
                st.status = s;
            }
        });
    }

    fn is_final(&self) -> bool {
        self.state.borrow().status.is_final()
    }

    async fn emit(&self, event: &str, data: Value) -> bool {
        let client = self.client.lock().await.clone();
        match client {
            Some(c) => c.emit(event, data).await.is_ok(),
            None => false,
        }
    }

    fn record_states(&self, states: &[(String, PrinterState)]) {
        self.state.send_modify(|st| st.printers.extend(states.iter().cloned()));
    }

    async fn moved(&self, station_id: &str, ip: &str) {
        self.emit("printer-moved", json!({ "stationId": station_id, "ip": ip })).await;
    }
}

async fn enqueue(ctx: &Arc<Ctx>, job: RelayPrintJob) {
    let key = queue_key(job.connection_type, &job.target_address, job.port_or_default());
    let mut lanes = ctx.lanes.lock().await;
    let tx = lanes.entry(key.clone()).or_insert_with(|| {
        let (tx, mut rx) = mpsc::unbounded_channel::<RelayPrintJob>();
        let ctx = ctx.clone();
        let key = key.clone();
        // One worker per printer: strict arrival order, other printers keep going.
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                ctx.queues.run(&key, process_job(&ctx, job)).await;
            }
        });
        tx
    });
    let _ = tx.send(job);
}

async fn process_job(ctx: &Arc<Ctx>, job: RelayPrintJob) {
    let mut local = ctx.cache.lock().await.clone();
    let res = dispatch_job(&job, &mut local).await;
    if let (Some(mac), Some((_, ip))) = (job.mac_address.as_deref().filter(|m| !m.is_empty()), res.healed_ip.as_ref()) {
        ctx.cache.lock().await.set(mac, ip);
    }
    ctx.emit("print-job-ack", ack_payload(&job, res.success, res.error.as_deref())).await;
    // A finished ticket also tells us the printer's health (the only signal for USB / Bluetooth printers).
    let state = status_after_job(&job, res.success, &local).await;
    let states = [(job.station_id.clone(), state)];
    ctx.record_states(&states);
    ctx.emit("printer-status", status_payload(&states)).await;
    if let Some((station, ip)) = &res.healed_ip {
        ctx.moved(station, ip).await;
    }
    ctx.state.send_modify(|st| {
        st.last_job = Some(JobSummary {
            job_id: job.job_id.clone(),
            station_id: job.station_id.clone(),
            station_name: job.station_name.clone(),
            order_ref: job.order_id.chars().take(8).collect(),
            success: res.success,
            error: res.error.clone(),
            at_unix: now_unix(),
        })
    });
}

async fn report_health(ctx: &Arc<Ctx>) {
    if ctx.state.borrow().status != RelayStatus::Online {
        return;
    }
    let watched = ctx.watched.lock().await.clone();
    if watched.is_empty() {
        return;
    }
    let mut local = ctx.cache.lock().await.clone();
    let results: Vec<StationHealth> = check_printers(&watched, &mut local, &ctx.queues).await;
    if results.is_empty() {
        return;
    }
    for h in &results {
        let mac = watched.iter().find(|p| p.station_id == h.station_id).and_then(|p| p.mac_address.as_deref()).filter(|m| !m.is_empty());
        if let (Some(mac), Some(ip)) = (mac, &h.healed_ip) {
            ctx.cache.lock().await.set(mac, ip);
        }
    }
    let states: Vec<(String, PrinterState)> = results.iter().map(|h| (h.station_id.clone(), h.state)).collect();
    ctx.record_states(&states);
    ctx.emit("printer-status", status_payload(&states)).await;
    for h in &results {
        if let Some(ip) = &h.healed_ip {
            ctx.moved(&h.station_id, ip).await;
        }
    }
}

fn build(cfg: &RelayConfig, ctx: &Arc<Ctx>) -> ClientBuilder {
    // Same auth as the Node relay with a token: `{ relayBranchId, token }`. Default socket.io path and transports.
    let mut b = ClientBuilder::new(cfg.address.clone())
        .auth(json!({ "relayBranchId": cfg.branch_id, "token": cfg.relay_token }))
        .reconnect(true)
        .reconnect_on_disconnect(true)
        .reconnect_delay(1000, 30_000);

    let c = ctx.clone();
    b = b.on(Event::Connect, move |_, client| {
        let ctx = c.clone();
        async move {
            if ctx.is_final() {
                let _ = client.disconnect().await;
                return;
            }
            *ctx.client.lock().await = Some(client);
            ctx.set_status(RelayStatus::Online);
            ctx.emit("join-relay", json!({ "branchId": ctx.branch_id })).await;
            tokio::spawn(async move { report_health(&ctx).await });
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on(Event::Error, move |p, _| {
        let ctx = c.clone();
        async move {
            let msg = first_json(p).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default();
            if !msg.contains("ConnectError") {
                return; // transport hiccups are handled by the reconnect loop
            }
            let _ = ctx.control.send(if is_permanent_auth_failure(&msg) { Control::Final(RelayStatus::SignedOut) } else { Control::Retry(msg) });
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on_reconnect(move || {
        let ctx = c.clone();
        async move {
            ctx.set_status(RelayStatus::Offline("Connection lost. Reconnecting...".into()));
            ReconnectSettings::new()
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on("relay-replaced", move |_, _| {
        let ctx = c.clone();
        async move {
            ctx.set_status(RelayStatus::Replaced);
            let _ = ctx.control.send(Control::Final(RelayStatus::Replaced));
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on("print-kot-job", move |p, _| {
        let ctx = c.clone();
        async move {
            for job in first_json(p).map(|v| parse_jobs(&v)).unwrap_or_default() {
                enqueue(&ctx, job).await;
            }
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on("printer-health-request", move |p, _| {
        let ctx = c.clone();
        async move {
            let list = first_json(p).map(|v| parse_watched(&v)).unwrap_or_default();
            ctx.state.send_modify(|st| st.stations = list.clone());
            *ctx.watched.lock().await = list;
            tokio::spawn(async move { report_health(&ctx).await });
        }
        .boxed()
    });

    let c = ctx.clone();
    b = b.on("scan-printers-request", move |p, _| {
        let ctx = c.clone();
        async move {
            let branch_id = first_json(p).and_then(|v| v.get("branchId").and_then(Value::as_str).map(String::from)).unwrap_or_else(|| ctx.branch_id.clone());
            // Not awaited here: a scan takes seconds and must not stall the socket's receive loop.
            tokio::spawn(async move {
                let printers = scan_subnet_for_printers(None, 9100).await;
                ctx.emit("scan-printers-response", json!({ "branchId": branch_id, "printers": printers })).await;
            });
        }
        .boxed()
    });
    b
}

async fn supervise(cfg: RelayConfig, ctx: Arc<Ctx>, mut control: mpsc::UnboundedReceiver<Control>) {
    let mut delay = Duration::from_secs(1);
    loop {
        ctx.set_status(RelayStatus::Connecting);
        match tokio::time::timeout(Duration::from_secs(20), build(&cfg, &ctx).connect()).await {
            Ok(Ok(client)) => {
                // The client reconnects by itself after drops; we only get a say on connect errors and replacement.
                let msg = control.recv().await;
                let _ = client.disconnect().await;
                *ctx.client.lock().await = None;
                match msg {
                    Some(Control::Final(s)) => {
                        ctx.set_status(s);
                        return;
                    }
                    Some(Control::Retry(reason)) => ctx.set_status(RelayStatus::Offline(reason)),
                    None => return,
                }
            }
            Ok(Err(e)) => ctx.set_status(RelayStatus::Offline(format!("Can't connect: {e}"))),
            Err(_) => ctx.set_status(RelayStatus::Offline("Can't connect: timed out".into())),
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

struct Running {
    ctx: Arc<Ctx>,
    tasks: Vec<JoinHandle<()>>,
}

/// What the UI holds. Cheap to clone.
#[derive(Clone)]
pub struct RelayHandle {
    state: Arc<watch::Sender<RelayState>>,
    running: Arc<Mutex<Option<Running>>>,
}

impl Default for RelayHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayHandle {
    pub fn new() -> Self {
        Self { state: Arc::new(watch::channel(RelayState::initial(RelayStatus::Stopped)).0), running: Arc::default() }
    }

    /// Watch for changes (status, last job, printer states).
    pub fn subscribe(&self) -> watch::Receiver<RelayState> {
        self.state.subscribe()
    }

    pub fn state(&self) -> RelayState {
        self.state.borrow().clone()
    }

    pub fn status(&self) -> RelayStatus {
        self.state.borrow().status.clone()
    }

    /// Starts (or restarts) the relay for this saved sign-in. Returns at once; progress arrives via `subscribe`.
    pub async fn start(&self, cfg: &RelayConfig) {
        self.stop().await;
        self.state.send_replace(RelayState::initial(RelayStatus::Connecting));
        let (control, rx) = mpsc::unbounded_channel();
        let ctx = Arc::new(Ctx {
            branch_id: cfg.branch_id.clone(),
            state: self.state.clone(),
            client: Mutex::new(None),
            cache: Mutex::default(),
            queues: PrintQueues::default(),
            watched: Mutex::default(),
            lanes: Mutex::default(),
            control,
        });
        let timer = {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(60));
                tick.tick().await; // first tick is immediate; the server's request covers startup
                loop {
                    tick.tick().await;
                    report_health(&ctx).await;
                }
            })
        };
        let sup = tokio::spawn(supervise(cfg.clone(), ctx.clone(), rx));
        *self.running.lock().await = Some(Running { ctx, tasks: vec![timer, sup] });
    }

    /// Stops printing and leaves the socket. Keeps the saved sign-in.
    pub async fn stop(&self) {
        if let Some(r) = self.running.lock().await.take() {
            for t in &r.tasks {
                t.abort();
            }
            r.ctx.lanes.lock().await.clear(); // ends the per-printer workers
            if let Some(c) = r.ctx.client.lock().await.take() {
                let _ = c.disconnect().await;
            }
            self.state.send_modify(|st| {
                st.stations.clear();
                if !st.status.is_final() {
                    st.status = RelayStatus::Stopped;
                }
            });
        }
    }

    /// Tells the server to revoke this relay, stops, and forgets the saved sign-in.
    /// Returns whether the server was reached (false: offline, so it stays revoked-pending until someone signs in again).
    pub async fn sign_out(&self, store: &Store) -> CoreResult<bool> {
        let ctx = self.running.lock().await.as_ref().map(|r| r.ctx.clone());
        let mut revoked = false;
        if let Some(ctx) = ctx {
            revoked = ctx.emit("relay-sign-out", json!({})).await;
            if revoked {
                tokio::time::sleep(Duration::from_millis(500)).await; // let the server write the revoke before we drop
            }
        }
        self.stop().await;
        self.state.send_replace(RelayState::initial(RelayStatus::Stopped));
        store.clear().map_err(|e| CoreError::new(ErrorKind::Storage, e.message))?;
        Ok(revoked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> RelayPrintJob {
        serde_json::from_value(json!({
            "jobId": "j1", "orderId": "o1234567890", "branchId": "b", "stationId": "s1", "stationName": "Kitchen",
            "connectionType": "network_ip", "targetAddress": "10.0.0.5", "port": 9100, "escposBase64": "AA==", "createdAt": ""
        }))
        .unwrap()
    }

    #[test]
    fn ack_shapes_match_node() {
        assert_eq!(ack_payload(&job(), true, None), json!({"jobId":"j1","stationId":"s1","status":"success"}));
        assert_eq!(ack_payload(&job(), false, Some("timed out")), json!({"jobId":"j1","stationId":"s1","status":"failed","error":"timed out"}));
    }

    #[test]
    fn status_shape_uses_server_state_names() {
        let v = status_payload(&[("s1".into(), PrinterState::PaperLow), ("s2".into(), PrinterState::Offline)]);
        assert_eq!(v, json!({"statuses":[{"stationId":"s1","state":"paper_low"},{"stationId":"s2","state":"offline"}]}));
    }

    #[test]
    fn parses_server_arrays_and_skips_bad_items() {
        let jobs = parse_jobs(&json!([{"jobId":"j"}, serde_json::to_value(json!({
            "jobId": "j1", "orderId": "o", "branchId": "b", "stationId": "s1", "stationName": "K",
            "connectionType": "usb_driver", "targetAddress": "EPSON", "escposBase64": "AA=="
        })).unwrap()]));
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].port_or_default(), 9100);
        let w = parse_watched(&json!([{"stationId":"a","connectionType":"network_ip","targetAddress":"10.0.0.5","port":9100,"macAddress":"aa:bb:cc:dd:ee:ff"}, 5]));
        assert_eq!(w.len(), 1);
        assert!(parse_jobs(&json!("nope")).is_empty());
    }

    #[test]
    fn parses_station_fields_new_and_old() {
        let w = parse_watched(&json!([
            {"stationId":"s1","name":"Main Kitchen","paperWidth":"58mm","isDefault":true,"connectionType":"network_ip","targetAddress":"192.168.1.200","port":9100,"macAddress":"aa:bb:cc:dd:ee:ff"},
            {"stationId":"s2","connectionType":"usb_driver","targetAddress":"EPSON"}
        ]));
        assert_eq!(w[0].name.as_deref(), Some("Main Kitchen"));
        assert_eq!(w[0].paper_width.as_deref(), Some("58mm"));
        assert!(w[0].is_default);
        assert!(w[1].name.is_none() && w[1].paper_width.is_none() && !w[1].is_default);
    }

    #[test]
    fn connect_errors_are_classified() {
        assert!(is_permanent_auth_failure("Received an ConnectError frame: {\"message\":\"Unauthorized: this relay was signed out\"}"));
        assert!(is_permanent_auth_failure("Invalid authentication token"));
        assert!(!is_permanent_auth_failure("Missing authentication"));
    }

    #[test]
    fn final_status_sticks() {
        let h = RelayHandle::new();
        let (control, _rx) = mpsc::unbounded_channel();
        let ctx = Ctx {
            branch_id: "b".into(), state: h.state.clone(), client: Mutex::default(), cache: Mutex::default(), queues: PrintQueues::default(),
            watched: Mutex::default(), lanes: Mutex::default(), control,
        };
        ctx.set_status(RelayStatus::Online);
        ctx.set_status(RelayStatus::Replaced);
        ctx.set_status(RelayStatus::Online);
        assert_eq!(h.status(), RelayStatus::Replaced);
    }

    /// Live check against a running ReQue server; see app/README.md. Needs REQUE_URL, REQUE_BRANCH_ID, REQUE_RELAY_TOKEN.
    #[tokio::test]
    #[ignore = "needs a running requeue-mvp server and a relay token"]
    async fn live_connects_to_real_server() {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let cfg = RelayConfig {
            address: env("REQUE_URL"), branch_id: env("REQUE_BRANCH_ID"), branch_name: String::new(), relay_id: String::new(),
            relay_token: env("REQUE_RELAY_TOKEN"), device_name: "test".into(),
        };
        let h = RelayHandle::new();
        let mut rx = h.subscribe();
        h.start(&cfg).await;
        tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|s| s.status == RelayStatus::Online)).await.expect("never went online").unwrap();
        h.stop().await;
    }

    /// A token the server refuses (revoked or bad) must end in SignedOut, not an endless retry.
    #[tokio::test]
    #[ignore = "needs a running server"]
    async fn live_refused_token_reports_signed_out() {
        let cfg = RelayConfig {
            address: std::env::var("REQUE_URL").expect("set REQUE_URL"), branch_id: "b".into(), branch_name: String::new(), relay_id: String::new(),
            relay_token: "revoked".into(), device_name: "test".into(),
        };
        let h = RelayHandle::new();
        let mut rx = h.subscribe();
        h.start(&cfg).await;
        tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|s| s.status == RelayStatus::SignedOut)).await.expect("never signed out").unwrap();
        h.stop().await;
    }

    /// Against tools/mock-socket-server.cjs only: it sends a health request and a job for a closed port.
    #[tokio::test]
    #[ignore = "needs tools/mock-socket-server.cjs"]
    async fn live_mock_job_is_acked_and_reported() {
        let cfg = RelayConfig {
            address: std::env::var("REQUE_URL").expect("set REQUE_URL"), branch_id: "branch-1".into(), branch_name: String::new(), relay_id: String::new(),
            relay_token: "test-relay-token".into(), device_name: "test".into(),
        };
        let h = RelayHandle::new();
        let mut rx = h.subscribe();
        h.start(&cfg).await;
        let st = tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|s| s.last_job.is_some())).await.expect("no job handled").unwrap().clone();
        let j = st.last_job.unwrap();
        assert!(!j.success && j.station_name == "Kitchen" && j.order_ref == "o1234567");
        assert_eq!(st.printers.get("st1"), Some(&PrinterState::Offline));
        h.stop().await;
    }
}
