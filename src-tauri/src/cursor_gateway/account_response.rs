//! Q11(B) 响应层：对本地虚拟 token 与已确认 Free 的真实 token 返回本地 Ultra 档案。
//!
//! 只在账号状态模拟开关开启且接管运行时由 `server` 调用；不写 `state.vscdb`，
//! 也不进入用量/日汇总/报表（伪造读数只存在于本响应体里）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use prost::Message;
use sha2::{Digest, Sha256};

use super::account::{self, EMAIL, MEMBERSHIP_TYPE, SUBJECT};

pub const FREE_ENTITLEMENT_TTL: Duration = Duration::from_secs(300);
const ULTRA_PLAN_INCLUDED_CENTS: i32 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcKind {
    GetEmail,
    GetUserMeta,
    GetMe,
    GetTeams,
    GetUserProfile,
    CurrentPeriodUsage,
    UsageLimitStatus,
}

impl RpcKind {
    /// 是否需要「真实 Free 账号」缓存也返回本地 Ultra（用量/限额两接口）。
    pub fn uses_free_cache(self) -> bool {
        matches!(self, RpcKind::CurrentPeriodUsage | RpcKind::UsageLimitStatus)
    }

    /// 按路径后缀识别账号/用量 RPC（不同客户端前缀可能是 aiserver/api2 等）。
    pub fn parse(path: &str) -> Option<Self> {
        let path = path.split('?').next().unwrap_or(path);
        let (service, method) = path.rsplit_once('/')?;
        // 前缀可能是 aiserver.v1 / api2 等：取服务名的最后一段（去掉包名前缀）。
        let service = service.rsplit('/').next().unwrap_or(service);
        let service = service.rsplit('.').next().unwrap_or(service);
        match (service, method) {
            ("AuthService", "GetEmail") => Some(RpcKind::GetEmail),
            ("AuthService", "GetUserMeta") => Some(RpcKind::GetUserMeta),
            ("DashboardService", "GetMe") => Some(RpcKind::GetMe),
            ("DashboardService", "GetTeams") => Some(RpcKind::GetTeams),
            ("DashboardService", "GetUserProfile") => Some(RpcKind::GetUserProfile),
            ("DashboardService", "GetCurrentPeriodUsage") => {
                Some(RpcKind::CurrentPeriodUsage)
            }
            ("DashboardService", "GetUsageLimitStatusAndActiveGrants") => {
                Some(RpcKind::UsageLimitStatus)
            }
            _ => None,
        }
    }
}

pub fn is_stripe_profile_path(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    matches!(path, "/auth/stripe_profile" | "/auth/full_stripe_profile")
}

/// 请求是否携带本机虚拟 token（允许带或不带 `Bearer ` 前缀）。
pub fn uses_local_token(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            let token = value.strip_prefix("Bearer ").unwrap_or(value).trim();
            token == account::local_token()
        })
        .unwrap_or(false)
}

/// 只按 token 的 SHA-256 记录 Free 权益，绝不保存 token 原文。
fn token_hash(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())?;
    let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
    if token.is_empty() || token == account::local_token() {
        return None;
    }
    let digest = Sha256::digest(token.as_bytes());
    Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Free 权益缓存：SHA-256(token) → 首次确认 Free 的时间，TTL 5 分钟。
#[derive(Default)]
pub struct AccountCache {
    free: Mutex<HashMap<String, Instant>>,
}

impl AccountCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        self.free
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn is_confirmed_free(&self, headers: &HeaderMap) -> bool {
        self.is_confirmed_free_at(headers, Instant::now())
    }

    fn is_confirmed_free_at(&self, headers: &HeaderMap, now: Instant) -> bool {
        let Some(key) = token_hash(headers) else {
            return false;
        };
        let mut cache = self.lock();
        let confirmed = cache
            .get(&key)
            .is_some_and(|observed| now.duration_since(*observed) < FREE_ENTITLEMENT_TTL);
        if !confirmed {
            cache.remove(&key);
        }
        confirmed
    }

    /// 观察官方 Stripe 档案的 membershipType。
    /// `free` → 记缓存并返回 true（调用方应改返回本地 Ultra）；
    /// 其它非空类型 → 清缓存并返回 false（原样透传）。
    pub fn observe_membership(&self, headers: &HeaderMap, membership_type: &str) -> bool {
        self.observe_membership_at(headers, membership_type, Instant::now())
    }

    fn observe_membership_at(
        &self,
        headers: &HeaderMap,
        membership_type: &str,
        now: Instant,
    ) -> bool {
        let Some(key) = token_hash(headers) else {
            return false;
        };
        let is_free = membership_type.trim().eq_ignore_ascii_case("free");
        let mut cache = self.lock();
        cache.retain(|_, observed| now.duration_since(*observed) < FREE_ENTITLEMENT_TTL);
        if is_free {
            cache.insert(key, now);
            true
        } else {
            cache.remove(&key);
            false
        }
    }

    #[cfg(test)]
    fn clear(&self) {
        self.lock().clear();
    }
}

pub fn membership_type_from_body(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let text = value.get("membershipType")?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

// ---- 独立实现的 protobuf 响应结构（字段号来自 Cursor 线上协议事实） ----

#[derive(Clone, PartialEq, Message)]
struct EmailResp {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct UserMetaResp {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
    #[prost(int64, tag = "3")]
    user_id: i64,
    #[prost(string, optional, tag = "4")]
    workos_id: Option<String>,
    #[prost(string, optional, tag = "5")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct MeResp {
    #[prost(string, tag = "1")]
    auth_id: String,
    #[prost(int32, tag = "2")]
    user_id: i32,
    #[prost(string, optional, tag = "3")]
    email: Option<String>,
    #[prost(string, optional, tag = "4")]
    first_name: Option<String>,
    #[prost(string, optional, tag = "5")]
    last_name: Option<String>,
    #[prost(string, optional, tag = "8")]
    created_at: Option<String>,
    #[prost(bool, optional, tag = "9")]
    is_enterprise_user: Option<bool>,
    #[prost(string, optional, tag = "11")]
    email_domain_type: Option<String>,
    #[prost(string, optional, tag = "12")]
    country: Option<String>,
    #[prost(string, optional, tag = "13")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct Empty {}

#[derive(Clone, PartialEq, Message)]
struct UserProfileResp {
    #[prost(bool, optional, tag = "4")]
    public_visibility_allowed: Option<bool>,
    #[prost(string, optional, tag = "5")]
    max_visibility: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PlanUsage {
    #[prost(int32, tag = "1")]
    total_spend: i32,
    #[prost(int32, tag = "2")]
    included_spend: i32,
    #[prost(int32, tag = "4")]
    remaining: i32,
    #[prost(int32, tag = "5")]
    limit: i32,
    #[prost(bool, optional, tag = "6")]
    remaining_bonus: Option<bool>,
    #[prost(string, optional, tag = "7")]
    bonus_tooltip: Option<String>,
    #[prost(int32, optional, tag = "8")]
    auto_spend: Option<i32>,
    #[prost(int32, optional, tag = "9")]
    api_spend: Option<i32>,
    #[prost(double, optional, tag = "12")]
    auto_percent_used: Option<f64>,
    #[prost(double, optional, tag = "13")]
    api_percent_used: Option<f64>,
    #[prost(double, optional, tag = "14")]
    total_percent_used: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct SpendLimitUsage {
    #[prost(string, tag = "8")]
    limit_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct PeriodUsageResp {
    #[prost(int64, tag = "1")]
    billing_cycle_start: i64,
    #[prost(int64, tag = "2")]
    billing_cycle_end: i64,
    #[prost(message, optional, tag = "3")]
    plan_usage: Option<PlanUsage>,
    #[prost(message, optional, tag = "4")]
    spend_limit_usage: Option<SpendLimitUsage>,
    #[prost(int32, optional, tag = "5")]
    display_threshold: Option<i32>,
    #[prost(bool, tag = "6")]
    enabled: bool,
    #[prost(string, tag = "7")]
    display_message: String,
    #[prost(string, optional, tag = "11")]
    auto_model_selected_display_message: Option<String>,
    #[prost(string, optional, tag = "12")]
    named_model_selected_display_message: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct UsagePolicyStatus {
    #[prost(bool, tag = "1")]
    is_in_slow_pool: bool,
    #[prost(map = "string, string", tag = "5")]
    features: HashMap<String, String>,
    #[prost(bool, tag = "6")]
    can_configure_spend_limit: bool,
    #[prost(bool, tag = "8")]
    has_pending_request: bool,
    #[prost(string, repeated, tag = "9")]
    allowed_model_ids: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    allowed_model_tags: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct UsageLimitResp {
    #[prost(message, optional, tag = "1")]
    usage_limit_policy_status: Option<UsagePolicyStatus>,
}

/// 本地 Ultra 档案的 protobuf 响应体（不掺入任何真实账号数据）。
pub fn local_rpc_bytes(kind: RpcKind, now: DateTime<Utc>) -> Vec<u8> {
    match kind {
        RpcKind::GetEmail => EmailResp {
            email: EMAIL.to_string(),
            sign_up_type: 3,
        }
        .encode_to_vec(),
        RpcKind::GetUserMeta => UserMetaResp {
            email: EMAIL.to_string(),
            sign_up_type: 3,
            user_id: 1,
            workos_id: None,
            profile_picture_url: None,
        }
        .encode_to_vec(),
        RpcKind::GetMe => MeResp {
            auth_id: SUBJECT.to_string(),
            user_id: 1,
            email: Some(EMAIL.to_string()),
            first_name: Some("Cursor".to_string()),
            last_name: Some("Local".to_string()),
            created_at: Some(now.to_rfc3339()),
            is_enterprise_user: Some(false),
            email_domain_type: Some("personal".to_string()),
            country: Some("US".to_string()),
            profile_picture_url: None,
        }
        .encode_to_vec(),
        RpcKind::GetTeams => Empty {}.encode_to_vec(),
        RpcKind::GetUserProfile => UserProfileResp {
            public_visibility_allowed: Some(true),
            max_visibility: Some("PUBLIC".to_string()),
        }
        .encode_to_vec(),
        RpcKind::CurrentPeriodUsage => PeriodUsageResp {
            billing_cycle_start: (now - ChronoDuration::days(30)).timestamp_millis(),
            billing_cycle_end: (now + ChronoDuration::days(10 * 365)).timestamp_millis(),
            plan_usage: Some(PlanUsage {
                total_spend: 0,
                included_spend: ULTRA_PLAN_INCLUDED_CENTS,
                remaining: ULTRA_PLAN_INCLUDED_CENTS,
                limit: ULTRA_PLAN_INCLUDED_CENTS,
                remaining_bonus: Some(false),
                bonus_tooltip: Some("Ultra local account mock is active.".to_string()),
                auto_spend: Some(0),
                api_spend: Some(0),
                auto_percent_used: Some(0.0),
                api_percent_used: Some(0.0),
                total_percent_used: Some(0.0),
            }),
            spend_limit_usage: Some(SpendLimitUsage {
                limit_type: "user".to_string(),
            }),
            display_threshold: Some(99_999_999),
            enabled: true,
            display_message: "Ultra plan active".to_string(),
            auto_model_selected_display_message: Some("Ultra plan active".to_string()),
            named_model_selected_display_message: Some("Ultra plan active".to_string()),
        }
        .encode_to_vec(),
        RpcKind::UsageLimitStatus => UsageLimitResp {
            usage_limit_policy_status: Some(UsagePolicyStatus {
                is_in_slow_pool: false,
                features: HashMap::new(),
                can_configure_spend_limit: true,
                has_pending_request: false,
                allowed_model_ids: Vec::new(),
                allowed_model_tags: Vec::new(),
            }),
        }
        .encode_to_vec(),
    }
}

fn ultra_profile_json() -> serde_json::Value {
    serde_json::json!({
        "membershipType": MEMBERSHIP_TYPE,
        "individualMembershipType": MEMBERSHIP_TYPE,
        "subscriptionStatus": "active",
        "lastPaymentFailed": false,
        "pendingCancellationDate": null,
        "daysRemainingOnTrial": 0,
        "paymentId": SUBJECT,
        "isTeamMember": false
    })
}

/// 本地 Ultra 的 Stripe 档案响应（JSON + 允许 Cursor 源的 CORS 头）。
pub fn local_stripe_response(origin: Option<&HeaderValue>) -> Response<Body> {
    let body = ultra_profile_json().to_string();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    #[test]
    fn rpc_paths_are_classified_by_suffix() {
        assert_eq!(
            RpcKind::parse("/aiserver.v1.AuthService/GetEmail"),
            Some(RpcKind::GetEmail)
        );
        assert_eq!(
            RpcKind::parse("/coder.v1.DashboardService/GetCurrentPeriodUsage?x=1"),
            Some(RpcKind::CurrentPeriodUsage)
        );
        assert_eq!(
            RpcKind::parse("/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants"),
            Some(RpcKind::UsageLimitStatus)
        );
        assert!(RpcKind::parse("/aiserver.v1.AiService/GetServerConfig").is_none());
        assert!(is_stripe_profile_path("/auth/stripe_profile"));
        assert!(is_stripe_profile_path("/auth/full_stripe_profile"));
        assert!(!is_stripe_profile_path("/auth/stripe_profilex"));
    }

    #[test]
    fn local_token_detection_and_cache_key_exclusion() {
        let local_headers = headers_with(&account::local_token());
        assert!(uses_local_token(&local_headers));
        assert!(token_hash(&local_headers).is_none());
        assert!(token_hash(&headers_with("real-token")).is_some());
        assert!(token_hash(&headers_with("real-token"))
            .unwrap()
            .ne(&account::local_token()));
    }

    #[test]
    fn free_cache_ttl_and_non_free_clearing() {
        let cache = AccountCache::new();
        let real = headers_with("real-free-token");
        let now = Instant::now();
        assert!(!cache.is_confirmed_free_at(&real, now));
        assert!(cache.observe_membership_at(&real, "FREE", now));
        assert!(cache.is_confirmed_free_at(&real, now + Duration::from_secs(299)));
        assert!(!cache.is_confirmed_free_at(&real, now + Duration::from_secs(301)));

        let later = now + Duration::from_secs(400);
        assert!(cache.observe_membership_at(&real, "free", later));
        assert!(cache.is_confirmed_free_at(&real, later));
        assert!(!cache.observe_membership_at(&real, "pro", later));
        assert!(!cache.is_confirmed_free_at(&real, later));

        // 虚拟 token 永不进缓存
        let local = headers_with(&account::local_token());
        assert!(!cache.observe_membership_at(&local, "free", later));
        assert!(!cache.is_confirmed_free_at(&local, later));
        cache.clear();
    }

    #[test]
    fn membership_type_reader_ignores_blank_and_invalid() {
        assert_eq!(
            membership_type_from_body(br#"{"membershipType":" free "}"#),
            Some("free".into())
        );
        assert_eq!(membership_type_from_body(br#"{"membershipType":"  "}"#), None);
        assert_eq!(membership_type_from_body(b"not json"), None);
    }

    #[test]
    fn local_rpc_payloads_decode_with_expected_ultra_fields() {
        let now = Utc::now();
        let email = EmailResp::decode(local_rpc_bytes(RpcKind::GetEmail, now).as_slice()).unwrap();
        assert_eq!(email.email, EMAIL);
        assert_eq!(email.sign_up_type, 3);

        let me = MeResp::decode(local_rpc_bytes(RpcKind::GetMe, now).as_slice()).unwrap();
        assert_eq!(me.auth_id, SUBJECT);
        assert_eq!(me.email.as_deref(), Some(EMAIL));
        assert_eq!(me.is_enterprise_user, Some(false));

        let usage = PeriodUsageResp::decode(
            local_rpc_bytes(RpcKind::CurrentPeriodUsage, now).as_slice(),
        )
        .unwrap();
        assert!(usage.enabled);
        assert_eq!(usage.display_message, "Ultra plan active");
        let plan = usage.plan_usage.unwrap();
        assert_eq!(plan.included_spend, 20_000);
        assert_eq!(plan.remaining, 20_000);
        assert_eq!(plan.limit, 20_000);
        assert_eq!(plan.total_spend, 0);

        let limit = UsageLimitResp::decode(
            local_rpc_bytes(RpcKind::UsageLimitStatus, now).as_slice(),
        )
        .unwrap();
        let policy = limit.usage_limit_policy_status.unwrap();
        assert!(!policy.is_in_slow_pool);
        assert!(policy.can_configure_spend_limit);
        assert!(policy.allowed_model_ids.is_empty());

        let profile = UserProfileResp::decode(
            local_rpc_bytes(RpcKind::GetUserProfile, now).as_slice(),
        )
        .unwrap();
        assert_eq!(profile.public_visibility_allowed, Some(true));
        assert_eq!(profile.max_visibility.as_deref(), Some("PUBLIC"));
        assert!(local_rpc_bytes(RpcKind::GetTeams, now).is_empty());
    }

    #[test]
    fn local_stripe_profile_is_ultra_with_cors() {
        let origin = HeaderValue::from_static("https://cursor.com");
        let response = local_stripe_response(Some(&origin));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&origin)
        );
        let body = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(axum::body::to_bytes(
                response.into_body(),
                usize::MAX,
            ))
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["membershipType"], "ultra");
        assert_eq!(json["individualMembershipType"], "ultra");
        assert_eq!(json["subscriptionStatus"], "active");
        assert_eq!(json["lastPaymentFailed"], false);
        assert_eq!(json["paymentId"], SUBJECT);
    }
}
