//! tRPC-over-HTTP client for the ReQue server (superjson transformer: bodies are `{"json": input}`).
//! Procedures and inputs are the ones in requeue-mvp: server/routers/auth.ts (`auth.login`), admin.ts (`admin.getBranches`),
//! station.ts (`station.list|update|create|testPrint|issueRelayToken`). The token goes out as `Authorization: Bearer`
//! (server/_core/auth.ts `getBearerToken`).
use super::{CoreError, CoreResult, ErrorKind};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct SessionUser {
    /// "RestaurantAdmin" (owner), "Staff" or "SuperAdmin".
    pub role: String,
    /// A Staff user flagged Manager (the server sends `isManager`, not `staffRole`).
    pub is_manager: bool,
    pub branch_id: Option<String>,
    pub branch_name: Option<String>,
    pub restaurant_id: Option<String>,
    pub name: String,
}

/// A login. Keep it in memory only; never write `token` to disk.
#[derive(Clone)]
pub struct Session {
    pub token: String,
    pub user: SessionUser,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("user", &self.user).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RelayToken {
    #[serde(rename = "relayId")]
    pub relay_id: String,
    pub token: String,
}

/// A kitchen station as `station.list` returns it (extra fields ignored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Station {
    pub id: String,
    pub name: String,
    pub connection_type: String,
    pub target_address: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub mac_address: Option<String>,
    pub paper_width: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default = "yes")]
    pub is_active: bool,
}

fn yes() -> bool {
    true
}

/// Where a station prints. `mac_address: None` is sent as null so an old MAC never lingers (it would mis-heal the IP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub connection_type: String,
    pub target_address: String,
    pub port: u16,
    pub mac_address: Option<String>,
    pub paper_width: String,
}

// ---- envelope (pure, unit-tested) ----

pub fn encode_body(input: &Value) -> String {
    json!({ "json": input }).to_string()
}

/// Query string value for GET calls.
pub fn encode_query(input: &Value) -> String {
    encode_body(input)
}

/// Success: `{"result":{"data":{"json": X}}}` -> X. Failure: `{"error":{"json":{"message":..}}}` -> the server's message.
pub fn decode_response(body: &str) -> CoreResult<Value> {
    let v: Value = serde_json::from_str(body).map_err(|_| CoreError::new(ErrorKind::Unreachable, "That address answered, but it doesn't look like a ReQue server."))?;
    if let Some(e) = v.pointer("/error/json") {
        let msg = e.get("message").and_then(Value::as_str).unwrap_or("The server refused the request.");
        let kind = if e.pointer("/data/code").and_then(Value::as_str) == Some("UNAUTHORIZED") { ErrorKind::NeedsSignIn } else { ErrorKind::Server };
        return Err(CoreError::new(kind, msg));
    }
    v.pointer("/result/data/json").cloned().ok_or_else(|| CoreError::new(ErrorKind::Unreachable, "That address answered, but it doesn't look like a ReQue server."))
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
}

pub struct Api {
    http: reqwest::Client,
    base: String,
}

impl Api {
    /// `base` must come from `address::normalize_address`.
    pub fn new(base: &str) -> Self {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().expect("http client");
        Self { http, base: base.trim_end_matches('/').to_string() }
    }

    async fn call(&self, mutation: bool, proc: &str, input: Option<Value>, token: Option<&str>) -> CoreResult<Value> {
        let url = format!("{}/api/trpc/{proc}", self.base);
        let mut req = if mutation {
            // A mutation with no input still needs a body for some servers; `{"json":null}` is what tRPC sends.
            self.http.post(&url).header("content-type", "application/json").body(encode_body(&input.unwrap_or(Value::Null)))
        } else {
            let r = self.http.get(&url);
            match input {
                Some(i) => r.query(&[("input", encode_query(&i))]),
                None => r,
            }
        };
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let unreachable = |_| CoreError::new(ErrorKind::Unreachable, format!("Couldn't reach {}. Check the address and this computer's internet.", self.base));
        let resp = req.send().await.map_err(unreachable)?;
        let status = resp.status();
        let text = resp.text().await.map_err(unreachable)?;
        decode_response(&text).map_err(|e| {
            if e.kind == ErrorKind::Unreachable {
                CoreError::new(e.kind, format!("{} doesn't look like a ReQue address ({status}).", self.base))
            } else {
                e
            }
        })
    }

    async fn typed<T: DeserializeOwned>(&self, mutation: bool, proc: &str, input: Option<Value>, s: &Session) -> CoreResult<T> {
        let v = self.call(mutation, proc, input, Some(&s.token)).await?;
        serde_json::from_value(v).map_err(|_| CoreError::new(ErrorKind::Server, "The server sent something unexpected. Is the app up to date?"))
    }

    /// `identifier` is an email or phone; the server's input field is called `phone`.
    pub async fn login(&self, identifier: &str, password: &str) -> CoreResult<Session> {
        let v = self.call(true, "auth.login", Some(json!({ "phone": identifier.trim(), "password": password })), None).await?;
        let token = str_of(&v, "token").ok_or_else(|| CoreError::new(ErrorKind::Server, "Sign-in worked but the server sent no session."))?;
        Ok(Session {
            token,
            user: SessionUser {
                role: str_of(&v, "role").unwrap_or_default(),
                is_manager: v.get("isManager").and_then(Value::as_bool).unwrap_or(false),
                branch_id: str_of(&v, "branchId"),
                branch_name: str_of(&v, "branchName"),
                restaurant_id: str_of(&v, "restaurantId"),
                name: str_of(&v, "name").unwrap_or_default(),
            },
        })
    }

    /// Owner: every active branch (`admin.getBranches`). Manager/staff: their one branch from the login.
    pub async fn list_branches(&self, s: &Session) -> CoreResult<Vec<Branch>> {
        if s.user.role == "RestaurantAdmin" {
            let v = self.call(false, "admin.getBranches", None, Some(&s.token)).await?;
            let list = v.as_array().cloned().unwrap_or_default();
            return Ok(list
                .iter()
                .filter(|b| b.get("archivedAt").is_none_or(Value::is_null) && b.get("isLocked").and_then(Value::as_bool) != Some(true))
                .filter_map(|b| Some(Branch { id: str_of(b, "branchId")?, name: str_of(b, "name").unwrap_or_default() }))
                .collect());
        }
        Ok(s.user.branch_id.clone().map(|id| Branch { id, name: s.user.branch_name.clone().unwrap_or_default() }).into_iter().collect())
    }

    pub async fn issue_relay_token(&self, s: &Session, branch_id: &str, device_name: &str) -> CoreResult<RelayToken> {
        self.typed(true, "station.issueRelayToken", Some(json!({ "branchId": branch_id, "deviceName": device_name })), s).await
    }

    pub async fn list_stations(&self, s: &Session, branch_id: &str) -> CoreResult<Vec<Station>> {
        let v = self.call(false, "station.list", Some(json!({ "branchId": branch_id })), Some(&s.token)).await?;
        serde_json::from_value(v.get("stations").cloned().unwrap_or(Value::Null)).map_err(|_| CoreError::new(ErrorKind::Server, "The server sent something unexpected. Is the app up to date?"))
    }

    pub async fn update_station(&self, s: &Session, branch_id: &str, station_id: &str, a: &Assignment) -> CoreResult<()> {
        self.call(true, "station.update", Some(update_input(branch_id, station_id, a)), Some(&s.token)).await.map(|_| ())
    }

    /// Returns the new station id.
    pub async fn create_station(&self, s: &Session, branch_id: &str, name: &str, a: &Assignment) -> CoreResult<String> {
        let mut input = update_input(branch_id, "", a);
        let o = input.as_object_mut().expect("object");
        o.remove("id");
        o.insert("name".into(), json!(name));
        let v = self.call(true, "station.create", Some(input), Some(&s.token)).await?;
        Ok(str_of(&v, "id").unwrap_or_default())
    }

    pub async fn test_print(&self, s: &Session, branch_id: &str, station_id: &str) -> CoreResult<()> {
        self.call(true, "station.testPrint", Some(json!({ "stationId": station_id, "branchId": branch_id })), Some(&s.token)).await.map(|_| ())
    }
}

fn update_input(branch_id: &str, station_id: &str, a: &Assignment) -> Value {
    json!({
        "id": station_id, "branchId": branch_id, "connectionType": a.connection_type, "targetAddress": a.target_address,
        "port": a.port, "macAddress": a.mac_address, "paperWidth": a.paper_width,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_superjson_envelope() {
        assert_eq!(encode_body(&json!({"phone":"a","password":"b"})), r#"{"json":{"password":"b","phone":"a"}}"#);
        assert_eq!(encode_query(&json!({"branchId":"x"})), r#"{"json":{"branchId":"x"}}"#);
    }

    #[test]
    fn decodes_success_and_ignores_superjson_meta() {
        // admin.getBranches: Dates travel as strings with a meta side-table
        let body = r#"{"result":{"data":{"json":[{"branchId":"b1","name":"Main","archivedAt":null,"createdAt":"2026-01-01T00:00:00.000Z"}],"meta":{"values":{"0.createdAt":["Date"]}}}}}"#;
        let v = decode_response(body).unwrap();
        assert_eq!(v[0]["branchId"], "b1");
    }

    #[test]
    fn surfaces_server_message() {
        let body = r#"{"error":{"json":{"message":"Invalid credentials.","code":-32001,"data":{"code":"UNAUTHORIZED","httpStatus":401,"path":"auth.login"}}}}"#;
        let e = decode_response(body).unwrap_err();
        assert_eq!(e.message, "Invalid credentials.");
        assert_eq!(e.kind, ErrorKind::NeedsSignIn);
        let e = decode_response(r#"{"error":{"json":{"message":"Manager or admin privileges required","data":{"code":"FORBIDDEN"}}}}"#).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Server, "Manager or admin privileges required"));
        assert_eq!(decode_response("<html>").unwrap_err().kind, ErrorKind::Unreachable);
    }

    #[test]
    fn station_list_and_relay_token_shapes() {
        let list = r#"{"stations":[{"id":"s1","branchId":"b","name":"Main Kitchen","connectionType":"network_ip","targetAddress":"192.168.1.50","port":9100,"macAddress":null,"paperWidth":"80mm","isDefault":true,"isActive":true,"createdAt":"2026-01-01T00:00:00.000Z"}],"routes":[],"relayOnline":false}"#;
        let v: Value = serde_json::from_str(list).unwrap();
        let st: Vec<Station> = serde_json::from_value(v["stations"].clone()).unwrap();
        assert_eq!((st[0].port, st[0].mac_address.clone()), (Some(9100), None));
        let t: RelayToken = serde_json::from_str(r#"{"relayId":"r1","token":"jwt"}"#).unwrap();
        assert_eq!(t.relay_id, "r1");
    }

    #[test]
    fn update_input_always_sends_mac() {
        let a = Assignment { connection_type: "usb_driver".into(), target_address: "EPSON".into(), port: 9100, mac_address: None, paper_width: "58mm".into() };
        let v = update_input("b", "s", &a);
        assert!(v["macAddress"].is_null() && v.as_object().unwrap().contains_key("macAddress"));
        assert_eq!(v["paperWidth"], "58mm");
    }
}
