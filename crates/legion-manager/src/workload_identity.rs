//! Workload identity issuance, SPIFFE derivation, and ES256 OIDC JWT / JWKS
//! support (DESIGN.md §6.11).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use legion_api::job::LABEL_CRON_JOB;
use legion_api::task::TaskSpec;
use legion_api::{Kind, Object, ObjectKey};
use legion_store::{Command, Precondition, Store};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tonic::Status;

use crate::api::ApiService;
use crate::join::SYSTEM_NAMESPACE;

/// Secret object in `legion-system` holding the cluster's ES256 P-256 signing
/// key for workload OIDC JWTs.
pub(crate) const OIDC_KEY_NAME: &str = "workload-oidc-key";

/// Authoritative identity derived from a stored `TaskSpec` on the leader.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedIdentity {
    /// Subject CN and RBAC principal (`service:<ns>/<svc>`, `job:<ns>/<job>`,
    /// or `cronjob:<ns>/<cj>`).
    pub rbac_name: String,
    /// SPIFFE URI SAN (`spiffe://<trust-domain>/ns/<ns>/...`).
    pub spiffe_id: String,
    /// DNS SANs (non-empty for Services).
    pub dns_names: Vec<String>,
    /// Workload kind (`"service"`, `"job"`, or `"cronjob"`).
    pub kind: &'static str,
    /// Owning workload name (service, job, or cronjob).
    pub owner: String,
    /// Certificate and JWT lifetime.
    pub ttl: Duration,
    /// Whether an ES256 OIDC JWT should also be issued.
    pub want_token: bool,
    /// Target audiences for the JWT (`aud` claim).
    pub audiences: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SigningKeyRecord {
    kid: String,
    pkcs8_b64: String,
}

/// Validates and normalizes a SPIFFE trust domain (lowercase DNS-like host).
pub fn normalize_trust_domain(raw: &str) -> Result<String, String> {
    let td = raw.trim().to_ascii_lowercase();
    if td.is_empty() || td.len() > 255 {
        return Err("trust domain must be 1 to 255 characters".into());
    }
    if !td
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_'))
        || td.starts_with('.')
        || td.ends_with('.')
        || td.contains("..")
    {
        return Err(format!("invalid SPIFFE trust domain {raw:?}"));
    }
    Ok(td)
}

/// Derives the authoritative workload identity for `task_obj` strictly from the
/// stored `TaskSpec` and store state (never from request-supplied strings).
pub(crate) fn resolve_for_task(
    store: &Store,
    trust_domain: &str,
    task_obj: &Object,
    spec: &TaskSpec,
) -> Result<ResolvedIdentity, Status> {
    let Some(id) = spec.pod.workload_identity() else {
        return Err(Status::failed_precondition(
            "task does not have workload identity enabled",
        ));
    };
    let ns = &task_obj.metadata.namespace;
    let (rbac_name, spiffe_id, dns_names, kind, owner) = if !spec.job {
        let svc = &spec.service;
        let mut dns = vec![
            svc.clone(),
            format!("{svc}.{ns}"),
            format!("{svc}.{ns}.legion"),
        ];
        if spec.stateful
            && let Some(slot) = spec.slot
        {
            dns.push(format!("{svc}-{slot}.{svc}.{ns}"));
            dns.push(format!("{svc}-{slot}.{svc}.{ns}.legion"));
        }
        (
            legion_api::rbac::service_user(ns, svc),
            format!("spiffe://{trust_domain}/ns/{ns}/svc/{svc}"),
            dns,
            "service",
            svc.clone(),
        )
    } else {
        // If this Job was spawned by a live CronJob, bind to the CronJob's
        // stable identity so one RoleBinding covers all scheduled runs.
        let cronjob = store
            .get(&ObjectKey::new(Kind::Job, ns, &spec.service))
            .ok()
            .flatten()
            .and_then(|j| j.metadata.labels.get(LABEL_CRON_JOB).cloned())
            .filter(|cj| {
                store
                    .get(&ObjectKey::new(Kind::CronJob, ns, cj))
                    .ok()
                    .flatten()
                    .is_some()
            });
        if let Some(cj) = cronjob {
            (
                legion_api::rbac::cronjob_user(ns, &cj),
                format!("spiffe://{trust_domain}/ns/{ns}/cronjob/{cj}"),
                Vec::new(),
                "cronjob",
                cj,
            )
        } else {
            let job = &spec.service;
            (
                legion_api::rbac::job_user(ns, job),
                format!("spiffe://{trust_domain}/ns/{ns}/job/{job}"),
                Vec::new(),
                "job",
                job.clone(),
            )
        }
    };
    let audiences = if id.audiences.is_empty() {
        vec!["legion".to_owned()]
    } else {
        id.audiences.clone()
    };
    Ok(ResolvedIdentity {
        rbac_name,
        spiffe_id,
        dns_names,
        kind,
        owner,
        ttl: id.ttl.as_std(),
        want_token: id.token || !id.audiences.is_empty(),
        audiences,
    })
}

/// The OIDC `iss` URL for workload JWTs: the cluster's HTTPS console URL when
/// configured, otherwise `https://<trust-domain>`.
pub(crate) fn issuer_url(api: &ApiService) -> String {
    if let Ok(url) = api.console_link()
        && !url.is_empty()
    {
        return url.trim_end_matches('/').to_owned();
    }
    format!("https://{}", api.trust_domain)
}

fn read_key_record(store: &Store) -> Result<Option<SigningKeyRecord>, Status> {
    let key = ObjectKey::new(Kind::Secret, SYSTEM_NAMESPACE, OIDC_KEY_NAME);
    let Some(obj) = store
        .get(&key)
        .map_err(|e| Status::internal(e.to_string()))?
    else {
        return Ok(None);
    };
    serde_json::from_value(obj.spec)
        .map(Some)
        .map_err(|e| Status::internal(format!("unreadable workload OIDC key: {e}")))
}

fn key_pair_from_record(rec: &SigningKeyRecord) -> Result<EcdsaKeyPair, Status> {
    let pkcs8 = STANDARD
        .decode(&rec.pkcs8_b64)
        .map_err(|e| Status::internal(format!("decoding workload OIDC key: {e}")))?;
    let rng = SystemRandom::new();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
        .map_err(|e| Status::internal(format!("loading workload OIDC key: {e}")))
}

fn generate_key_record() -> Result<SigningKeyRecord, Status> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|e| Status::internal(format!("generating workload OIDC key: {e}")))?;
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|e| Status::internal(format!("parsing generated workload OIDC key: {e}")))?;
    let hash = Sha256::digest(kp.public_key().as_ref());
    let kid: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    Ok(SigningKeyRecord {
        kid,
        pkcs8_b64: STANDARD.encode(pkcs8.as_ref()),
    })
}

/// Ensures the cluster's ES256 workload OIDC signing key exists in
/// `legion-system` (creating it through Raft if absent).
async fn ensure_key_record(api: &ApiService) -> Result<SigningKeyRecord, Status> {
    if let Some(rec) = read_key_record(&api.store)? {
        return Ok(rec);
    }
    let rec = generate_key_record()?;
    let spec = serde_json::to_value(&rec).expect("serialises");
    let obj = Object::new(Kind::Secret, SYSTEM_NAMESPACE, OIDC_KEY_NAME, spec);
    let _ = api
        .write(Command::Put {
            object: obj,
            precondition: Precondition::MustNotExist,
        })
        .await;
    read_key_record(&api.store)?
        .ok_or_else(|| Status::internal("workload OIDC signing key could not be initialized"))
}

/// Mints an RFC 7519 ES256 JWT for a workload identity.
pub(crate) async fn mint_jwt(
    api: &ApiService,
    resolved: &ResolvedIdentity,
    namespace: &str,
    task_name: &str,
    task_uid: &str,
) -> Result<String, Status> {
    let rec = ensure_key_record(api).await?;
    let kp = key_pair_from_record(&rec)?;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let exp_s = now_s.saturating_add(resolved.ttl.as_secs());
    let iss = issuer_url(api);
    let jti = legion_pki::random_secret();
    sign_jwt(
        &kp,
        &rec.kid,
        &iss,
        resolved,
        namespace,
        task_name,
        task_uid,
        now_s,
        exp_s,
        &jti[..32],
    )
}

#[allow(clippy::too_many_arguments)]
fn sign_jwt(
    kp: &EcdsaKeyPair,
    kid: &str,
    iss: &str,
    resolved: &ResolvedIdentity,
    namespace: &str,
    task_name: &str,
    task_uid: &str,
    iat: u64,
    exp: u64,
    jti: &str,
) -> Result<String, Status> {
    let header = serde_json::json!({
        "alg": "ES256",
        "typ": "JWT",
        "kid": kid,
    });
    let claims = serde_json::json!({
        "iss": iss,
        "sub": resolved.spiffe_id,
        "aud": resolved.audiences,
        "iat": iat,
        "nbf": iat.saturating_sub(5),
        "exp": exp,
        "jti": jti,
        "legion": {
            "namespace": namespace,
            "kind": resolved.kind,
            "owner": resolved.owner,
            "subject": resolved.rbac_name,
            "task": task_name,
            "uid": task_uid,
        }
    });
    let hdr_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).expect("serialises"));
    let pay_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).expect("serialises"));
    let signing_input = format!("{hdr_b64}.{pay_b64}");
    let rng = SystemRandom::new();
    let sig = kp
        .sign(&rng, signing_input.as_bytes())
        .map_err(|e| Status::internal(format!("signing workload JWT: {e}")))?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Returns the OIDC discovery document (`/.well-known/openid-configuration`).
pub(crate) fn discovery_json(issuer: &str) -> serde_json::Value {
    let base = issuer.trim_end_matches('/');
    serde_json::json!({
        "issuer": base,
        "jwks_uri": format!("{base}/.well-known/jwks.json"),
        "id_token_signing_alg_values_supported": ["ES256"],
        "subject_types_supported": ["public"],
        "response_types_supported": ["id_token"],
    })
}

/// Returns the public JSON Web Key Set (`/.well-known/jwks.json`) for verifying
/// workload ES256 JWTs.
pub(crate) fn jwks_json(store: &Store) -> Result<serde_json::Value, Status> {
    let Some(rec) = read_key_record(store)? else {
        return Ok(serde_json::json!({ "keys": [] }));
    };
    let kp = key_pair_from_record(&rec)?;
    Ok(jwk_set_from_keypair(&rec.kid, &kp))
}

fn jwk_set_from_keypair(kid: &str, kp: &EcdsaKeyPair) -> serde_json::Value {
    let pub_bytes = kp.public_key().as_ref();
    // Uncompressed SEC1 point for P-256: 0x04 || X (32 bytes) || Y (32 bytes).
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return serde_json::json!({ "keys": [] });
    }
    let x = URL_SAFE_NO_PAD.encode(&pub_bytes[1..33]);
    let y = URL_SAFE_NO_PAD.encode(&pub_bytes[33..65]);
    serde_json::json!({
        "keys": [{
            "kty": "EC",
            "crv": "P-256",
            "use": "sig",
            "alg": "ES256",
            "kid": kid,
            "x": x,
            "y": y,
        }]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    #[test]
    fn trust_domain_validation() {
        assert_eq!(
            normalize_trust_domain("Legion.Local").unwrap(),
            "legion.local"
        );
        assert_eq!(
            normalize_trust_domain("prod.example.org").unwrap(),
            "prod.example.org"
        );
        assert!(normalize_trust_domain("").is_err());
        assert!(normalize_trust_domain("bad/domain").is_err());
        assert!(normalize_trust_domain(".leading.dot").is_err());
        assert!(normalize_trust_domain("two..dots").is_err());
    }

    #[test]
    fn es256_jwt_verifies_against_published_jwks() {
        let rec = generate_key_record().unwrap();
        let kp = key_pair_from_record(&rec).unwrap();
        let resolved = ResolvedIdentity {
            rbac_name: "service:shop/api".into(),
            spiffe_id: "spiffe://legion.local/ns/shop/svc/api".into(),
            dns_names: vec!["api".into()],
            kind: "service",
            owner: "api".into(),
            ttl: Duration::from_secs(3600),
            want_token: true,
            audiences: vec!["sts.amazonaws.com".into()],
        };
        let token = sign_jwt(
            &kp,
            &rec.kid,
            "https://console.example.com",
            &resolved,
            "shop",
            "api-1",
            "uid-1",
            1_700_000_000,
            1_700_003_600,
            "jti-123",
        )
        .unwrap();

        let jwks = jwk_set_from_keypair(&rec.kid, &kp);
        let key = &jwks["keys"][0];
        assert_eq!(key["kty"], "EC");
        assert_eq!(key["crv"], "P-256");
        assert_eq!(key["alg"], "ES256");
        assert_eq!(key["kid"], rec.kid);

        // Reconstruct uncompressed SEC1 public key from JWK x & y and verify signature.
        let x = URL_SAFE_NO_PAD.decode(key["x"].as_str().unwrap()).unwrap();
        let y = URL_SAFE_NO_PAD.decode(key["y"].as_str().unwrap()).unwrap();
        let mut sec1 = Vec::with_capacity(65);
        sec1.push(0x04);
        sec1.extend_from_slice(&x);
        sec1.extend_from_slice(&y);

        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let pub_key = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &sec1);
        pub_key.verify(signing_input.as_bytes(), &sig).unwrap();

        let payload: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(payload["iss"], "https://console.example.com");
        assert_eq!(payload["sub"], "spiffe://legion.local/ns/shop/svc/api");
        assert_eq!(payload["aud"], serde_json::json!(["sts.amazonaws.com"]));
        assert_eq!(payload["legion"]["subject"], "service:shop/api");

        let disc = discovery_json("https://console.example.com/");
        assert_eq!(disc["issuer"], "https://console.example.com");
        assert_eq!(
            disc["jwks_uri"],
            "https://console.example.com/.well-known/jwks.json"
        );
    }
}
