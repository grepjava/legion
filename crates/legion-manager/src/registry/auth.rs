//! Authentication and namespace RBAC for Legion's built-in cluster OCI registry
//! (DESIGN.md §6.10).
//!
//! Two credential paths are supported:
//! 1. **Cluster mTLS**: verified client certificate from the TLS handshake.
//!    - `admin` / `manager`: full pull/push/delete across all namespaces.
//!    - `worker`: pull-only across namespaces (cross-namespace pod references
//!      are gated at `Objects.Apply` time).
//!    - `user`: evaluated against live `RoleBinding`s (`view` = pull,
//!      `edit`/`admin` = push & delete).
//! 2. **Stateless HMAC-SHA256 Bearer/Basic tokens**: signed with a cluster-wide
//!    secret key stored in `legion-system` (`registry-token-key`) so every
//!    manager verifies tokens locally without Raft writes.
//!    - Leader-minted `Build` tokens are scoped strictly to `<ns>:push`.
//!    - User tokens issued via `Cluster.RegistryToken` are capped by both their
//!      embedded scopes and live `RoleBinding`s.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use legion_api::data::DataSpec;
use legion_api::rbac::NamespaceRole;
use legion_api::{Kind, Object, ObjectKey};
use legion_pki::{Identity, Role};
use legion_store::{Command, Precondition, Store};
use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::api::ApiService;
use crate::join::SYSTEM_NAMESPACE;

/// Config object in `legion-system` holding the hex-encoded 32-byte HMAC key
/// shared by all managers for stateless registry token verification.
pub(crate) const TOKEN_KEY_NAME: &str = "registry-token-key";

/// Username conventionally used when passing a Legion registry token via Basic auth.
pub(crate) const TOKEN_USERNAME: &str = "_token";

/// Default lifetime of user tokens from `Cluster.RegistryToken` (1 hour).
pub(crate) const DEFAULT_USER_TTL: Duration = Duration::from_secs(3600);

/// Maximum lifetime of user tokens from `Cluster.RegistryToken` (24 hours).
pub(crate) const MAX_USER_TTL: Duration = Duration::from_secs(24 * 3600);

/// Lifetime of leader-minted tokens for in-cluster `Build` sessions (2 hours,
/// matching `BUILD_LIMIT`).
pub(crate) const BUILD_TOKEN_TTL: Duration = Duration::from_secs(2 * 3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Pull,
    Push,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallerAuth {
    /// Cluster admin, manager mTLS cert, or admin-scoped token.
    Admin(String),
    /// Node worker mTLS cert: pull-only.
    Worker(String),
    /// Human user via mTLS (`scopes: None` -> full live RBAC) or token
    /// (`scopes: Some(...)` -> intersection of token scopes and live RBAC).
    User {
        name: String,
        scopes: Option<Vec<String>>,
    },
    /// Leader-minted short-lived build token scoped strictly to one namespace.
    Build { namespace: String, push: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TokenClaims {
    /// Subject (`admin`, user name, or `build:<ns>/<name>`).
    sub: String,
    /// `"admin"`, `"user"`, or `"build"`.
    role: String,
    /// Scope entries: `"*"` (admin all), `"<ns>:pull"`, or `"<ns>:push"`.
    scopes: Vec<String>,
    /// Expiration timestamp, seconds since Unix epoch.
    exp: u64,
}

/// Reads the cluster's registry token signing key from `legion-system`, or `None`
/// if not yet initialized.
pub(crate) fn read_token_key(store: &Store) -> Result<Option<Vec<u8>>, String> {
    let key = ObjectKey::new(Kind::Config, SYSTEM_NAMESPACE, TOKEN_KEY_NAME);
    let Some(obj) = store.get(&key).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let data: DataSpec = legion_api::parse(&obj.spec).map_err(|e| e.to_string())?;
    let bytes = data.bytes().map_err(|e| e.message)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Ensures the cluster's registry token signing key exists in `legion-system`
/// (creating it through Raft if absent) and returns its bytes.
pub(crate) async fn ensure_token_key(api: &ApiService) -> Result<Vec<u8>, String> {
    if let Some(k) = read_token_key(&api.store)? {
        return Ok(k);
    }
    let secret_hex = legion_pki::random_secret();
    let spec = serde_json::to_value(DataSpec {
        text: Some(secret_hex),
        data: None,
        external: None,
    })
    .map_err(|e| e.to_string())?;
    let mut obj = Object::new(Kind::Config, SYSTEM_NAMESPACE, TOKEN_KEY_NAME, spec);
    legion_api::admit::admit(&mut obj).map_err(|e| e.to_string())?;
    let _ = api
        .write(Command::Put {
            object: obj,
            precondition: Precondition::MustNotExist,
        })
        .await;
    // Re-read whichever key won the race.
    read_token_key(&api.store)?
        .ok_or_else(|| "registry token key could not be initialized".to_owned())
}

/// Signs a stateless HMAC-SHA256 registry token.
pub(crate) fn mint_token(
    key: &[u8],
    sub: &str,
    role: &str,
    scopes: Vec<String>,
    ttl: Duration,
) -> Result<(String, i64), String> {
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let exp = now_s.saturating_add(ttl.as_secs().max(60));
    let claims = TokenClaims {
        sub: sub.to_owned(),
        role: role.to_owned(),
        scopes,
        exp,
    };
    let payload = serde_json::to_vec(&claims).map_err(|e| e.to_string())?;
    let encoded = URL_SAFE_NO_PAD.encode(&payload);
    let msg = format!("v1.{encoded}");
    let sig = sign(key, msg.as_bytes());
    let token = format!("{msg}.{}", URL_SAFE_NO_PAD.encode(&sig));
    Ok((token, (exp as i64) * 1000))
}

/// Verifies a stateless HMAC-SHA256 registry token and returns the resulting [`CallerAuth`].
pub(crate) fn verify_token(key: &[u8], token: &str) -> Result<CallerAuth, String> {
    let mut parts = token.split('.');
    let (Some(ver), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("malformed registry token".to_owned());
    };
    if ver != "v1" {
        return Err("unsupported registry token version".to_owned());
    }
    let sig = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "malformed token signature".to_owned())?;
    let msg = format!("{ver}.{payload_b64}");
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(&k, msg.as_bytes(), &sig).map_err(|_| "invalid token signature".to_owned())?;
    let payload = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "malformed token payload".to_owned())?;
    let claims: TokenClaims =
        serde_json::from_slice(&payload).map_err(|_| "unreadable token payload".to_owned())?;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if claims.exp < now_s {
        return Err("registry token expired".to_owned());
    }
    match claims.role.as_str() {
        "admin" => {
            if claims.scopes.iter().any(|s| s == "*") {
                Ok(CallerAuth::Admin(claims.sub))
            } else {
                // Admin issued a namespace-restricted token: enforce its scopes.
                Ok(CallerAuth::User {
                    name: format!("__scoped_admin__:{}", claims.sub),
                    scopes: Some(claims.scopes),
                })
            }
        }
        "user" => Ok(CallerAuth::User {
            name: claims.sub,
            scopes: Some(claims.scopes),
        }),
        "build" => {
            // Expected single scope "<ns>:push" or "<ns>:pull".
            let Some(first) = claims.scopes.first() else {
                return Err("build token missing scope".to_owned());
            };
            let Some((ns, perm)) = first.split_once(':') else {
                return Err("malformed build token scope".to_owned());
            };
            Ok(CallerAuth::Build {
                namespace: ns.to_owned(),
                push: perm == "push",
            })
        }
        _ => Err("unknown token role".to_owned()),
    }
}

/// Extracts caller authentication from either the TLS peer certificate (mTLS) or
/// the `Authorization` header (`Bearer <token>` or `Basic <user>:<token>`).
///
/// An explicit `Authorization` header takes precedence over mTLS when present
/// (so a builder node with a Worker mTLS cert can push using its Build Bearer token).
pub(crate) fn authenticate(
    store: &Store,
    peer_cert: Option<&[u8]>,
    auth_header: Option<&str>,
) -> Result<Option<CallerAuth>, String> {
    if let Some(hdr) = auth_header {
        let hdr = hdr.trim();
        let token = if let Some(t) = hdr
            .strip_prefix("Bearer ")
            .or_else(|| hdr.strip_prefix("bearer "))
        {
            Some(t.trim().to_owned())
        } else if let Some(b) = hdr
            .strip_prefix("Basic ")
            .or_else(|| hdr.strip_prefix("basic "))
        {
            let decoded = STANDARD
                .decode(b.trim())
                .map_err(|_| "invalid Basic authorization header".to_owned())?;
            let pair = String::from_utf8(decoded)
                .map_err(|_| "non-UTF-8 Basic authorization header".to_owned())?;
            let (_user, pass) = pair
                .split_once(':')
                .ok_or_else(|| "malformed Basic authorization header".to_owned())?;
            Some(pass.to_owned())
        } else {
            return Err("unsupported Authorization scheme".to_owned());
        };
        if let Some(tok) = token {
            let key = read_token_key(store)?
                .ok_or_else(|| "registry token verification key not initialized".to_owned())?;
            return verify_token(&key, &tok).map(Some);
        }
    }

    if let Some(der) = peer_cert {
        let id = legion_pki::identity(der).map_err(|e| e.to_string())?;
        if matches!(id.role, Role::Worker | Role::Manager)
            && let Ok(issued) = legion_pki::issued_at(der)
        {
            crate::removed::check(store, &id.name, issued).map_err(|s| s.message().to_owned())?;
        }
        return Ok(Some(caller_from_identity(id)));
    }

    Ok(None)
}

fn caller_from_identity(id: Identity) -> CallerAuth {
    match id.role {
        Role::Admin | Role::Manager => CallerAuth::Admin(id.name),
        Role::Worker => CallerAuth::Worker(id.name),
        Role::User | Role::Workload => CallerAuth::User {
            name: id.name,
            scopes: None,
        },
    }
}

/// Checks whether `auth` may perform `action` on `repo` (`<namespace>/<name>`).
pub(crate) fn authorize(
    store: &Store,
    auth: &CallerAuth,
    repo: &str,
    action: Action,
) -> Result<(), String> {
    let Some((namespace, _)) = repo.split_once('/') else {
        return Err("repository must be <namespace>/<name>".to_owned());
    };
    if legion_api::validate_name(namespace).is_err() {
        return Err(format!("invalid namespace {namespace:?}"));
    }
    match auth {
        CallerAuth::Admin(_) => Ok(()),
        CallerAuth::Worker(node) => {
            if action == Action::Pull {
                Ok(())
            } else {
                Err(format!("worker {node} may only pull from the registry"))
            }
        }
        CallerAuth::Build {
            namespace: allowed,
            push,
        } => {
            if allowed != namespace {
                return Err(format!(
                    "build token is scoped to namespace {allowed}, not {namespace}"
                ));
            }
            if action == Action::Pull || *push {
                Ok(())
            } else {
                Err("build token does not grant push permission".to_owned())
            }
        }
        CallerAuth::User { name, scopes } => {
            if let Some(scopes) = scopes
                && !scope_allows(scopes, namespace, action)
            {
                return Err(format!(
                    "token does not allow {:?} in namespace {namespace}",
                    action
                ));
            }
            // Scoped admin token already passed scope check above.
            if name.starts_with("__scoped_admin__:") {
                return Ok(());
            }
            let need = match action {
                Action::Pull => NamespaceRole::View,
                Action::Push | Action::Delete => NamespaceRole::Edit,
            };
            let caller = crate::authz::Caller::User(name.clone());
            let roles = caller
                .roles(store)
                .map_err(|s| s.message().to_owned())?
                .unwrap_or_default();
            match roles.get(namespace).copied() {
                Some(r) if r >= need => Ok(()),
                Some(r) => Err(format!(
                    "user {name} has role {r} in namespace {namespace}; {:?} requires {need}",
                    action
                )),
                None => Err(format!("user {name} has no role in namespace {namespace}")),
            }
        }
    }
}

/// Returns `None` if `auth` can read all namespaces (admin/manager/worker), or
/// `Some(set)` of namespaces `auth` may read for `/v2/_catalog` filtering.
pub(crate) fn readable_namespaces(
    store: &Store,
    auth: &CallerAuth,
) -> Result<Option<BTreeSet<String>>, String> {
    match auth {
        CallerAuth::Admin(_) | CallerAuth::Worker(_) => Ok(None),
        CallerAuth::Build { namespace, .. } => {
            let mut set = BTreeSet::new();
            set.insert(namespace.clone());
            Ok(Some(set))
        }
        CallerAuth::User { name, scopes } => {
            if name.starts_with("__scoped_admin__:") {
                let mut set = BTreeSet::new();
                if let Some(sc) = scopes {
                    for entry in sc {
                        if entry == "*" {
                            return Ok(None);
                        }
                        if let Some((ns, _)) = entry.split_once(':') {
                            set.insert(ns.to_owned());
                        }
                    }
                }
                return Ok(Some(set));
            }
            let caller = crate::authz::Caller::User(name.clone());
            let roles = caller
                .roles(store)
                .map_err(|s| s.message().to_owned())?
                .unwrap_or_default();
            let mut set: BTreeSet<String> = roles.into_keys().collect();
            if let Some(sc) = scopes {
                set.retain(|ns| scope_allows(sc, ns, Action::Pull));
            }
            Ok(Some(set))
        }
    }
}

fn scope_allows(scopes: &[String], namespace: &str, action: Action) -> bool {
    scopes.iter().any(|s| {
        if s == "*" {
            return true;
        }
        let Some((ns, perm)) = s.split_once(':') else {
            return false;
        };
        if ns != namespace {
            return false;
        }
        match action {
            Action::Pull => perm == "pull" || perm == "push",
            Action::Push | Action::Delete => perm == "push",
        }
    })
}

fn sign(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, msg).as_ref().to_vec()
}

/// Builds a Docker config JSON (`{"auths": {...}}`) containing `token` for both
/// `local` and the concrete `address`, used by in-cluster `Build` sessions.
pub(crate) fn docker_config_for_token(address: &str, token: &str) -> Vec<u8> {
    let encoded = STANDARD.encode(format!("{TOKEN_USERNAME}:{token}"));
    let mut auths = serde_json::Map::new();
    let entry = serde_json::json!({ "auth": encoded });
    auths.insert(
        legion_api::registry::CLUSTER_REGISTRY.to_owned(),
        entry.clone(),
    );
    if !address.is_empty() {
        auths.insert(address.to_owned(), entry);
    }
    serde_json::to_vec(&serde_json::json!({ "auths": auths })).expect("serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_and_reject_tampering() {
        let key = b"super-secret-cluster-registry-key-32b";
        let (tok, exp) = mint_token(
            key,
            "build:shop/web-1",
            "build",
            vec!["shop:push".into()],
            Duration::from_secs(300),
        )
        .unwrap();
        assert!(exp > 0);
        let auth = verify_token(key, &tok).unwrap();
        assert_eq!(
            auth,
            CallerAuth::Build {
                namespace: "shop".into(),
                push: true,
            }
        );

        // Tampering fails signature verification.
        let bad = format!("{tok}x");
        assert!(verify_token(key, &bad).is_err());

        // Wrong key fails.
        assert!(verify_token(b"other-key", &tok).is_err());
    }
}
