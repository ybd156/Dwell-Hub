//! 访问身份与业务鉴权。
//!
//! 两种信任模型：
//! - **飞牛统一网关**（Unix Socket）：网关已校验 NAS 登录态，并在转发时附带
//!   `X-Trim-Userid` / `X-Trim-Isadmin` / `X-Trim-Username`。只有监听 Unix Socket 的
//!   路由实例信任这些 Header；普通 TCP 端口实例一律忽略它们，防止伪造。
//! - **本机直连**（TCP，独立运行）：没有网关身份，视为本机管理员，行为与旧版一致。
//!
//! 网关只负责「已登录」，业务权限由这里判断：飞牛管理员拥有全部权限；普通成员按
//! 中枢设置 `access.members` 处理——`denied`（禁止访问）、`readonly`（只读，默认）、
//! `control`（可控制设备/场景/安防，但不能改中枢配置）。

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::backend::HubBackend;

/// 普通飞牛成员的访问策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberPolicy {
    /// 不允许使用中枢（除 `/auth/me` 与健康检查外全部 403）。
    Denied,
    /// 只读：可查看设备、房间、场景与实时推送。
    Readonly,
    /// 可控制：在只读基础上可下发设备指令、执行场景、切换安防与标记消息已读。
    Control,
}

impl Default for MemberPolicy {
    fn default() -> Self {
        Self::Readonly
    }
}

impl MemberPolicy {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "denied" | "none" | "off" => Some(Self::Denied),
            "readonly" | "read_only" | "read-only" => Some(Self::Readonly),
            "control" | "control_devices" => Some(Self::Control),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Readonly => "readonly",
            Self::Control => "control",
        }
    }
}

/// 当前请求的身份。由网关鉴权中间件写入请求扩展，处理函数用 `Extension<Identity>` 读取。
#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    /// 飞牛 UID；本机直连为 `local`。
    pub uid: String,
    /// 飞牛用户名；本机直连为 `本机管理员`。
    pub username: String,
    /// 是否拥有管理员权限（飞牛管理员或本机直连）。
    pub is_admin: bool,
    /// `admin` / `member`。
    pub role: &'static str,
    /// `fnos`（统一网关）或 `local`（TCP 直连）。
    pub source: &'static str,
}

impl Identity {
    pub fn local() -> Self {
        Self {
            uid: "local".to_string(),
            username: "本机管理员".to_string(),
            is_admin: true,
            role: "admin",
            source: "local",
        }
    }
}

/// 监听实例的信任模型。
#[derive(Debug, Clone)]
pub(crate) enum Trust {
    Local,
    Gateway { prefix: String },
}

/// 中间件状态：信任模型 + 后端（读取成员策略）。
#[derive(Clone)]
pub(crate) struct AuthLayerState {
    pub trust: Trust,
    pub backend: Arc<dyn HubBackend>,
}

/// `GET /api/v1/auth/me` 的响应：前端据此显示当前飞牛账号与可用操作。
#[derive(Debug, Clone, Serialize)]
pub struct AuthMe {
    pub source: &'static str,
    pub uid: String,
    pub username: String,
    pub is_admin: bool,
    pub role: &'static str,
    /// 当前普通成员策略（管理员始终拥有全部权限）。
    pub member_policy: MemberPolicy,
    /// 是否允许查看中枢数据（设备、场景、实时推送）。
    pub can_view: bool,
    /// 是否允许控制设备/场景/安防。
    pub can_control: bool,
    /// 是否允许修改中枢配置（账号、摄像头、自动化、更新、成员策略等）。
    pub can_admin: bool,
}

impl AuthMe {
    pub fn for_identity(identity: &Identity, policy: MemberPolicy) -> Self {
        let (can_view, can_control) = if identity.is_admin {
            (true, true)
        } else {
            match policy {
                MemberPolicy::Denied => (false, false),
                MemberPolicy::Readonly => (true, false),
                MemberPolicy::Control => (true, true),
            }
        };
        Self {
            source: identity.source,
            uid: identity.uid.clone(),
            username: identity.username.clone(),
            is_admin: identity.is_admin,
            role: identity.role,
            member_policy: policy,
            can_view,
            can_control,
            can_admin: identity.is_admin,
        }
    }
}

/// 请求体：`PUT /api/v1/access`。
#[derive(Debug, Clone, Deserialize)]
pub struct AccessBody {
    pub member_policy: MemberPolicy,
}

/// `GET /api/v1/access` 的响应。
#[derive(Debug, Clone, Serialize)]
pub struct AccessView {
    pub member_policy: MemberPolicy,
    /// 仅说明性字段：当前身份是否为管理员。
    pub is_admin: bool,
}

fn error_json(status: StatusCode, code: &'static str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// 重写请求 URI 的路径部分（保留查询串）。
fn rewrite_path(uri: &Uri, new_path: &str) -> Option<Uri> {
    let path_and_query = match uri.query() {
        Some(q) => format!("{new_path}?{q}"),
        None => new_path.to_string(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// 网关鉴权 + 业务权限中间件。
pub(crate) async fn gateway_auth(
    State(layer): State<AuthLayerState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Trust::Gateway { prefix } = &layer.trust else {
        req.extensions_mut().insert(Identity::local());
        return next.run(req).await;
    };

    let original_path = req.uri().path().to_string();
    let prefix_slash = format!("{prefix}/");
    let normalized = if original_path == *prefix {
        // 网关入口不带尾斜杠时，重定向到带斜杠的地址，页面里的相对资源（assets/...）才能正确解析。
        let mut loc = format!("{prefix}/");
        if let Some(q) = req.uri().query() {
            loc.push('?');
            loc.push_str(q);
        }
        return (
            StatusCode::PERMANENT_REDIRECT,
            [(header::LOCATION, HeaderValue::from_str(&loc).unwrap_or_else(|_| HeaderValue::from_static("/")))],
        )
            .into_response();
    } else if let Some(rest) = original_path.strip_prefix(&prefix_slash) {
        format!("/{rest}")
    } else {
        // 网关若已剥离前缀，这里保持原路径；两种转发方式都兼容。
        original_path.clone()
    };
    if normalized != original_path {
        match rewrite_path(req.uri(), &normalized) {
            Some(uri) => *req.uri_mut() = uri,
            None => return error_json(StatusCode::BAD_REQUEST, "bad_path", "请求路径非法"),
        }
    }

    // 只信任网关转发的身份头；这些头由 fnOS 覆盖写入，客户端无法伪造。
    let headers = req.headers();
    let uid = headers
        .get("x-trim-userid")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(uid) = uid else {
        let is_api = normalized.starts_with("/api/");
        return if is_api {
            error_json(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "缺少飞牛网关身份，请从飞牛 OS 桌面应用入口打开",
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                "未通过飞牛统一网关认证，请从飞牛 OS 桌面打开栖居 Dwell-Hub。",
            )
                .into_response()
        };
    };
    let username = headers
        .get("x-trim-username")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| format!("用户{uid}"));
    let is_admin = headers
        .get("x-trim-isadmin")
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            let v = v.trim();
            v.eq_ignore_ascii_case("true") || v == "1"
        })
        .unwrap_or(false);
    let identity = Identity {
        uid,
        username,
        is_admin,
        role: if is_admin { "admin" } else { "member" },
        source: "fnos",
    };

    let policy = layer.backend.member_policy();
    if normalized.starts_with("/api/") && !identity.is_admin {
        if let Some(resp) = member_forbidden(&identity, policy, req.method(), &normalized) {
            return resp;
        }
    }
    req.extensions_mut().insert(identity);
    next.run(req).await
}

/// 判断普通成员是否有权访问某个 API；返回 `Some(403)` 表示拒绝。
fn member_forbidden(
    identity: &Identity,
    policy: MemberPolicy,
    method: &Method,
    path: &str,
) -> Option<Response> {
    // 永远允许：身份自述与健康检查（供前端判断显示无权限页/连接状态）。
    if path == "/api/v1/auth/me" || path == "/api/v1/health" {
        return None;
    }
    if policy == MemberPolicy::Denied {
        return Some(forbidden(identity, policy, "当前飞牛账号未被允许使用家庭中枢"));
    }
    let read_allowed = matches!(
        path,
        "/api/v1/snapshot"
            | "/api/v1/devices"
            | "/api/v1/app"
            | "/api/v1/adapters"
            | "/api/v1/ws"
    ) || path.starts_with("/api/v1/devices/")
        && !path.ends_with("/commands")
        && !path.ends_with("/room")
        && !path.ends_with("/display");
    if read_allowed && (method == Method::GET || method == Method::HEAD) {
        return None;
    }
    if policy == MemberPolicy::Control {
        if control_allowed(method, path) {
            return None;
        }
    }
    let message = match policy {
        MemberPolicy::Readonly => "当前飞牛账号为只读成员，无权执行此操作",
        _ => "当前飞牛账号权限不足，该操作仅管理员可执行",
    };
    Some(forbidden(identity, policy, message))
}

fn control_allowed(method: &Method, path: &str) -> bool {
    if method == Method::POST && path.starts_with("/api/v1/devices/") && path.ends_with("/commands") {
        return true;
    }
    if method == Method::POST && path.starts_with("/api/v1/app/scenes/") && path.ends_with("/run") {
        return true;
    }
    if method == Method::PUT && path == "/api/v1/app/security" {
        return true;
    }
    if method == Method::POST && path == "/api/v1/app/messages/read" {
        return true;
    }
    false
}

fn forbidden(identity: &Identity, policy: MemberPolicy, message: &str) -> Response {
    let _ = (identity, policy);
    error_json(StatusCode::FORBIDDEN, "forbidden", message)
}

/// `GET /api/v1/auth/me`：当前身份与权限。
pub(crate) async fn me(
    State(state): State<crate::rest::AppState>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Response {
    let policy = state.backend.member_policy();
    Json(AuthMe::for_identity(&identity, policy)).into_response()
}

/// `GET /api/v1/access`：读取普通成员策略（仅管理员可访问）。
pub(crate) async fn get_access(
    State(state): State<crate::rest::AppState>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Response {
    Json(AccessView {
        member_policy: state.backend.member_policy(),
        is_admin: identity.is_admin,
    })
    .into_response()
}

/// `PUT /api/v1/access`：修改普通成员策略（仅管理员可访问）。
pub(crate) async fn put_access(
    State(state): State<crate::rest::AppState>,
    axum::Extension(identity): axum::Extension<Identity>,
    payload: Result<Json<AccessBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(j) => j,
        Err(e) => return error_json(StatusCode::BAD_REQUEST, "invalid_json", &e.body_text()),
    };
    match state.backend.set_member_policy(body.member_policy) {
        Ok(()) => Json(AccessView {
            member_policy: state.backend.member_policy(),
            is_admin: identity.is_admin,
        })
        .into_response(),
        Err(e) => crate::rest::app_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_parse_and_names() {
        assert_eq!(MemberPolicy::parse("readonly"), Some(MemberPolicy::Readonly));
        assert_eq!(MemberPolicy::parse("CONTROL"), Some(MemberPolicy::Control));
        assert_eq!(MemberPolicy::parse("denied"), Some(MemberPolicy::Denied));
        assert_eq!(MemberPolicy::parse("nope"), None);
        assert_eq!(MemberPolicy::Readonly.as_str(), "readonly");
    }

    #[test]
    fn auth_me_permissions_follow_policy() {
        let member = Identity {
            uid: "1001".into(),
            username: "alice".into(),
            is_admin: false,
            role: "member",
            source: "fnos",
        };
        assert!(!AuthMe::for_identity(&member, MemberPolicy::Denied).can_view);
        let ro = AuthMe::for_identity(&member, MemberPolicy::Readonly);
        assert!(ro.can_view && !ro.can_control && !ro.can_admin);
        let ctl = AuthMe::for_identity(&member, MemberPolicy::Control);
        assert!(ctl.can_view && ctl.can_control && !ctl.can_admin);
        let admin = Identity {
            is_admin: true,
            role: "admin",
            ..member.clone()
        };
        let a = AuthMe::for_identity(&admin, MemberPolicy::Denied);
        assert!(a.can_view && a.can_control && a.can_admin);
    }

    #[test]
    fn member_permission_matrix() {
        let member = Identity {
            uid: "1001".into(),
            username: "alice".into(),
            is_admin: false,
            role: "member",
            source: "fnos",
        };
        // 只读：可看快照，不能控制，也不能看账号/摄像头。
        assert!(member_forbidden(&member, MemberPolicy::Readonly, &Method::GET, "/api/v1/snapshot").is_none());
        assert!(member_forbidden(&member, MemberPolicy::Readonly, &Method::POST, "/api/v1/devices/x/commands").is_some());
        assert!(member_forbidden(&member, MemberPolicy::Readonly, &Method::GET, "/api/v1/accounts").is_some());
        assert!(member_forbidden(&member, MemberPolicy::Readonly, &Method::GET, "/api/v1/cameras").is_some());
        // 可控制：允许指令、场景、安防，仍不能改配置。
        assert!(member_forbidden(&member, MemberPolicy::Control, &Method::POST, "/api/v1/devices/x/commands").is_none());
        assert!(member_forbidden(&member, MemberPolicy::Control, &Method::POST, "/api/v1/app/scenes/s1/run").is_none());
        assert!(member_forbidden(&member, MemberPolicy::Control, &Method::PUT, "/api/v1/app/security").is_none());
        assert!(member_forbidden(&member, MemberPolicy::Control, &Method::PUT, "/api/v1/devices/x/room").is_some());
        assert!(member_forbidden(&member, MemberPolicy::Control, &Method::POST, "/api/v1/update/apply").is_some());
        // 禁止：除身份/健康检查外全部拒绝。
        assert!(member_forbidden(&member, MemberPolicy::Denied, &Method::GET, "/api/v1/snapshot").is_some());
        assert!(member_forbidden(&member, MemberPolicy::Denied, &Method::GET, "/api/v1/auth/me").is_none());
    }
}
