//! gRPC `Cluster.Registry*` RPC handlers for Legion's built-in cluster OCI
//! registry (DESIGN.md §6.10).

use std::time::Duration;

use legion_api::Kind;
use legion_api::rbac::NamespaceRole;
use legion_api::registry::{RegistryRepo, RegistryStatus, RegistryTag, validate_repo};
use legion_proto::v1 as pb;
use tonic::{Request, Response, Status};

use crate::api::{ApiService, check_namespace, forwarded_for};
use crate::authz::{Caller, Verb};
use crate::image_ops::leader_client;

use super::{auth, canonical_address, gc, read_endpoints};

fn internal(e: impl std::fmt::Display) -> Status {
    Status::internal(e.to_string())
}

fn require_registry(api: &ApiService) -> Result<&std::sync::Arc<super::State>, Status> {
    api.registry.as_ref().ok_or_else(|| {
        Status::failed_precondition(
            "the built-in cluster registry is not enabled on this manager \
             (start with --registry-listen)",
        )
    })
}

pub(crate) async fn status(
    api: &ApiService,
    req: Request<pb::RegistryStatusRequest>,
) -> Result<Response<pb::RegistryStatusResponse>, Status> {
    let caller = api.caller(&req)?;
    if let Some(mut leader) = leader_client(api, &req)? {
        return leader
            .registry_status(forwarded_for(req.into_inner(), &caller)?)
            .await;
    }
    api.consistent().await?;
    let status = match &api.registry {
        Some(reg) => reg.status().await.map_err(internal)?,
        None => {
            let endpoints: Vec<_> = read_endpoints(&api.store)
                .map_err(internal)?
                .into_values()
                .collect();
            let address = canonical_address(&api.store).unwrap_or_default();
            let backend = endpoints
                .first()
                .map(|e| e.backend.clone())
                .unwrap_or_default();
            RegistryStatus {
                enabled: !endpoints.is_empty(),
                address,
                backend,
                endpoints,
                ..Default::default()
            }
        }
    };
    let status_json = serde_json::to_vec(&status).map_err(internal)?;
    Ok(Response::new(pb::RegistryStatusResponse { status_json }))
}

pub(crate) async fn list(
    api: &ApiService,
    req: Request<pb::RegistryListRequest>,
) -> Result<Response<pb::RegistryListResponse>, Status> {
    let caller = api.caller(&req)?;
    if let Some(mut leader) = leader_client(api, &req)? {
        return leader
            .registry_list(forwarded_for(req.into_inner(), &caller)?)
            .await;
    }
    api.consistent().await?;
    let reg = require_registry(api)?;
    let filter_ns = req.into_inner().namespace;
    if !filter_ns.is_empty() {
        check_namespace(&filter_ns)?;
        caller.check(&api.store, Verb::Read, Kind::Build, &filter_ns)?;
    }

    let repos = reg.storage.list_repos().await.map_err(internal)?;
    let mut out = Vec::new();
    for repo in repos {
        let Some((ns, _)) = repo.split_once('/') else {
            continue;
        };
        if !filter_ns.is_empty() && ns != filter_ns {
            continue;
        }
        if !caller.may(&api.store, Verb::Read, Kind::Build, ns) {
            continue;
        }
        let tags: Vec<RegistryTag> = reg
            .storage
            .list_tags(&repo)
            .await
            .map_err(internal)?
            .into_iter()
            .map(|t| RegistryTag {
                tag: t.tag,
                digest: t.digest,
                media_type: t.media_type,
                size: t.size,
                updated_ms: t.updated_ms,
            })
            .collect();
        let all_manifests = reg.storage.list_manifests(&repo).await.map_err(internal)?;
        let tagged_digests: std::collections::HashSet<&str> =
            tags.iter().map(|t| t.digest.as_str()).collect();
        let untagged_manifests = all_manifests
            .iter()
            .filter(|m| !tagged_digests.contains(m.digest.as_str()))
            .count() as u64;
        out.push(RegistryRepo {
            name: repo.clone(),
            namespace: ns.to_owned(),
            tags,
            untagged_manifests,
        });
    }
    let repos_json = serde_json::to_vec(&out).map_err(internal)?;
    Ok(Response::new(pb::RegistryListResponse { repos_json }))
}

pub(crate) async fn delete(
    api: &ApiService,
    req: Request<pb::RegistryDeleteRequest>,
) -> Result<Response<pb::RegistryDeleteResponse>, Status> {
    let target = crate::audit::target(
        "RegistryImage",
        &req.get_ref().repository,
        &req.get_ref().reference,
    );
    let audit = api.audit_point(&req, "registry-delete", target);
    let res = async {
        let caller = api.caller(&req)?;
        if let Some(mut leader) = leader_client(api, &req)? {
            return leader
                .registry_delete(forwarded_for(req.into_inner(), &caller)?)
                .await;
        }
        api.consistent().await?;
        let reg = require_registry(api)?;
        let inner = req.into_inner();
        let (ns, _) = validate_repo(&inner.repository).map_err(Status::invalid_argument)?;
        check_namespace(ns)?;
        caller.check(&api.store, Verb::Write, Kind::Build, ns)?;
        if inner.reference.trim().is_empty() {
            return Err(Status::invalid_argument("a tag or digest is required"));
        }
        let removed = reg
            .storage
            .delete_manifest(&inner.repository, &inner.reference)
            .await
            .map_err(internal)?;
        if !removed {
            return Err(Status::not_found(format!(
                "{}:{} not found in cluster registry",
                inner.repository, inner.reference
            )));
        }
        Ok(Response::new(pb::RegistryDeleteResponse {}))
    }
    .await;
    api.audit_end(audit, res)
}

pub(crate) async fn run_gc(
    api: &ApiService,
    req: Request<pb::RegistryGcRequest>,
) -> Result<Response<pb::RegistryGcResponse>, Status> {
    let target = crate::audit::target(
        "Registry",
        "",
        if req.get_ref().dry_run {
            "dry-run"
        } else {
            "gc"
        },
    );
    let audit = api.audit_point(&req, "registry-gc", target);
    let res = async {
        let caller = api.caller(&req)?;
        if let Some(mut leader) = leader_client(api, &req)? {
            return leader
                .registry_gc(forwarded_for(req.into_inner(), &caller)?)
                .await;
        }
        api.consistent().await?;
        caller.require_all("run registry garbage collection")?;
        let reg = require_registry(api)?;
        let inner = req.into_inner();
        let grace = if inner.force_grace || inner.grace_secs > 0 {
            Duration::from_secs(inner.grace_secs)
        } else {
            gc::DEFAULT_GRACE
        };
        let report = reg.run_gc(inner.dry_run, grace).await.map_err(internal)?;
        let report_json = serde_json::to_vec(&report).map_err(internal)?;
        Ok(Response::new(pb::RegistryGcResponse { report_json }))
    }
    .await;
    api.audit_end(audit, res)
}

pub(crate) async fn token(
    api: &ApiService,
    req: Request<pb::RegistryTokenRequest>,
) -> Result<Response<pb::RegistryTokenResponse>, Status> {
    let caller = api.caller(&req)?;
    if let Some(mut leader) = leader_client(api, &req)? {
        return leader
            .registry_token(forwarded_for(req.into_inner(), &caller)?)
            .await;
    }
    api.consistent().await?;
    let address = api
        .registry
        .as_ref()
        .map(|r| r.address.clone())
        .or_else(|| canonical_address(&api.store))
        .ok_or_else(|| {
            Status::failed_precondition(
                "the built-in cluster registry is not enabled (start a manager with --registry-listen)",
            )
        })?;

    let inner = req.into_inner();
    let ttl = if inner.ttl_secs == 0 {
        auth::DEFAULT_USER_TTL
    } else {
        Duration::from_secs(inner.ttl_secs).clamp(Duration::from_secs(60), auth::MAX_USER_TTL)
    };

    let (sub, role, scopes) = match &caller {
        Caller::All => {
            if inner.namespace.is_empty() {
                ("admin".to_owned(), "admin", vec!["*".to_owned()])
            } else {
                check_namespace(&inner.namespace)?;
                let perm = if inner.push { "push" } else { "pull" };
                (
                    "admin".to_owned(),
                    "admin",
                    vec![format!("{}:{perm}", inner.namespace)],
                )
            }
        }
        Caller::User(name) => {
            let roles = caller.roles(&api.store)?.unwrap_or_default();
            if !inner.namespace.is_empty() {
                check_namespace(&inner.namespace)?;
                let need = if inner.push {
                    NamespaceRole::Edit
                } else {
                    NamespaceRole::View
                };
                match roles.get(&inner.namespace).copied() {
                    Some(r) if r >= need => {}
                    Some(r) => {
                        return Err(Status::permission_denied(format!(
                            "user {name} has role {r} in namespace {}; registry token requires {need}",
                            inner.namespace
                        )));
                    }
                    None => {
                        return Err(Status::permission_denied(format!(
                            "user {name} has no role in namespace {}",
                            inner.namespace
                        )));
                    }
                }
                let perm = if inner.push { "push" } else { "pull" };
                (
                    name.clone(),
                    "user",
                    vec![format!("{}:{perm}", inner.namespace)],
                )
            } else {
                let mut scopes = Vec::new();
                for (ns, r) in roles {
                    let perm = if inner.push && r >= NamespaceRole::Edit {
                        "push"
                    } else {
                        "pull"
                    };
                    scopes.push(format!("{ns}:{perm}"));
                }
                if scopes.is_empty() {
                    return Err(Status::permission_denied(format!(
                        "user {name} has no namespace roles for a registry token"
                    )));
                }
                (name.clone(), "user", scopes)
            }
        }
    };

    let key = auth::ensure_token_key(api).await.map_err(internal)?;
    let (token, expires_ms) = auth::mint_token(&key, &sub, role, scopes, ttl).map_err(internal)?;
    let ca_pem = api
        .peer_tls
        .as_ref()
        .map(|c| c.ca_pem())
        .unwrap_or_default();

    Ok(Response::new(pb::RegistryTokenResponse {
        token,
        username: auth::TOKEN_USERNAME.to_owned(),
        address,
        expires_ms,
        ca_pem,
    }))
}
