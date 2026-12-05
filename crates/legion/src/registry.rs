//! `legion registry`: inspect, manage, garbage-collect, and authenticate to
//! Legion's built-in cluster OCI registry (DESIGN.md §6.10).

use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::Subcommand;
use legion_api::registry::{RegistryGcReport, RegistryRepo, RegistryStatus, parse_local_ref};
use legion_proto::v1 as pb;
use legion_proto::v1::cluster_client::ClusterClient;
use tonic::transport::Channel;

#[derive(Subcommand, Debug)]
pub enum RegistryCommand {
    /// Show the built-in cluster registry status, endpoint, storage backend, and usage
    Status {
        /// Print raw JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// List repositories and tags stored in the built-in cluster registry
    #[command(alias = "ls")]
    List {
        /// Filter to a single namespace
        #[arg(short = 'n', long)]
        namespace: Option<String>,
        /// Print raw JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Delete a tag or manifest digest from the built-in cluster registry
    #[command(alias = "rm")]
    Delete {
        /// Image reference: `<ns>/<name>:<tag>`, `<ns>/<name>@sha256:...`, or `local://...`
        reference: String,
    },
    /// Run mark-and-sweep garbage collection on the built-in cluster registry
    Gc {
        /// Report what would be removed without deleting anything
        #[arg(long)]
        dry_run: bool,
        /// Minimum age before unreferenced manifests/blobs are swept (e.g. `15m`, `0s`)
        #[arg(long)]
        grace: Option<legion_api::quantity::Duration>,
        /// Print raw JSON instead of a summary
        #[arg(long)]
        json: bool,
    },
    /// Mint a short-lived Bearer/Basic token for the built-in cluster registry
    Token {
        /// Scope the token to a single namespace
        #[arg(short = 'n', long)]
        namespace: Option<String>,
        /// Grant push and delete permission (requires `edit` role in the namespace)
        #[arg(long)]
        push: bool,
        /// Token lifetime (default: 1h, max: 24h)
        #[arg(long)]
        ttl: Option<legion_api::quantity::Duration>,
        /// Print raw JSON (includes token, username, address, expiresMs, caPem)
        #[arg(long)]
        json: bool,
    },
    /// Authenticate local OCI tools (`legion local`, `podman`, `skopeo`, `docker`)
    /// to the built-in cluster registry
    Login {
        /// Scope the login token to a single namespace
        #[arg(short = 'n', long)]
        namespace: Option<String>,
        /// Grant push and delete permission (requires `edit` role in the namespace)
        #[arg(long)]
        push: bool,
        /// Token lifetime (default: 1h, max: 24h)
        #[arg(long)]
        ttl: Option<legion_api::quantity::Duration>,
        /// Path to the OCI authfile to update (default: standard containers/docker authfile)
        #[arg(long, value_name = "PATH")]
        authfile: Option<PathBuf>,
        /// Write the cluster CA PEM here for `--ca-cert` / `podman --cert-dir`
        #[arg(long, value_name = "PATH")]
        ca_out: Option<PathBuf>,
    },
}

pub async fn run(
    mut cluster: ClusterClient<Channel>,
    command: RegistryCommand,
) -> anyhow::Result<()> {
    match command {
        RegistryCommand::Status { json } => {
            let resp = cluster
                .registry_status(pb::RegistryStatusRequest {})
                .await?
                .into_inner();
            let status: RegistryStatus =
                serde_json::from_slice(&resp.status_json).context("decoding registry status")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            if !status.enabled {
                println!("built-in cluster registry: disabled");
                println!("hint: start a manager with --registry-listen 0.0.0.0:5000");
                return Ok(());
            }
            println!("status:       enabled");
            println!("address:      {}", status.address);
            println!("backend:      {}", status.backend);
            println!("repositories: {}", status.repositories);
            println!("tags:         {}", status.tags);
            println!("manifests:    {}", status.manifests);
            println!("blobs:        {}", status.blobs);
            println!("storage:      {}", fmt_bytes(status.bytes));
            if !status.endpoints.is_empty() {
                println!("endpoints:");
                for ep in &status.endpoints {
                    println!("  {}  {}  ({})", ep.node_name, ep.address, ep.backend);
                }
            }
            if let Some(gc) = &status.last_gc {
                println!(
                    "last gc:      removed {} manifests, {} blobs, {} uploads ({} reclaimed)",
                    gc.manifests_removed,
                    gc.blobs_removed,
                    gc.uploads_removed,
                    fmt_bytes(gc.bytes_reclaimed)
                );
            }
            Ok(())
        }
        RegistryCommand::List { namespace, json } => {
            let resp = cluster
                .registry_list(pb::RegistryListRequest {
                    namespace: namespace.unwrap_or_default(),
                })
                .await?
                .into_inner();
            let repos: Vec<RegistryRepo> = serde_json::from_slice(&resp.repos_json)
                .context("decoding registry repository list")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&repos)?);
                return Ok(());
            }
            if repos.is_empty() {
                println!("no images in built-in cluster registry");
                return Ok(());
            }
            println!("{:<36}  {:<18}  {:<19}  SIZE", "IMAGE", "TAG", "DIGEST");
            for repo in repos {
                if repo.tags.is_empty() {
                    println!(
                        "{:<36}  {:<18}  {:<19}  ({} untagged)",
                        format!("local://{}", repo.name),
                        "<untagged>",
                        "-",
                        repo.untagged_manifests
                    );
                    continue;
                }
                for tag in repo.tags {
                    let short = short_digest(&tag.digest);
                    println!(
                        "{:<36}  {:<18}  {:<19}  {}",
                        format!("local://{}", repo.name),
                        tag.tag,
                        short,
                        fmt_bytes(tag.size)
                    );
                }
            }
            Ok(())
        }
        RegistryCommand::Delete { reference } => {
            let (repo, target) = split_delete_ref(&reference)?;
            cluster
                .registry_delete(pb::RegistryDeleteRequest {
                    repository: repo.clone(),
                    reference: target.clone(),
                })
                .await?;
            println!("deleted local://{repo}:{target}");
            Ok(())
        }
        RegistryCommand::Gc {
            dry_run,
            grace,
            json,
        } => {
            let (grace_secs, force_grace) = match grace {
                Some(d) => (d.as_std().as_secs(), true),
                None => (0, false),
            };
            let resp = cluster
                .registry_gc(pb::RegistryGcRequest {
                    dry_run,
                    grace_secs,
                    force_grace,
                })
                .await?
                .into_inner();
            let report: RegistryGcReport =
                serde_json::from_slice(&resp.report_json).context("decoding GC report")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            let prefix = if report.dry_run {
                "dry-run: would remove"
            } else {
                "removed"
            };
            println!(
                "{prefix} {} manifests, {} blobs, {} uploads ({} reclaimed); kept {} manifests, {} blobs",
                report.manifests_removed,
                report.blobs_removed,
                report.uploads_removed,
                fmt_bytes(report.bytes_reclaimed),
                report.manifests_kept,
                report.blobs_kept,
            );
            Ok(())
        }
        RegistryCommand::Token {
            namespace,
            push,
            ttl,
            json,
        } => {
            let resp = cluster
                .registry_token(pb::RegistryTokenRequest {
                    namespace: namespace.unwrap_or_default(),
                    push,
                    ttl_secs: ttl.map_or(0, |d| d.as_std().as_secs()),
                })
                .await?
                .into_inner();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "token": resp.token,
                        "username": resp.username,
                        "address": resp.address,
                        "expiresMs": resp.expires_ms,
                        "caPem": resp.ca_pem,
                    }))?
                );
            } else {
                println!("{}", resp.token);
            }
            Ok(())
        }
        RegistryCommand::Login {
            namespace,
            push,
            ttl,
            authfile,
            ca_out,
        } => {
            let resp = cluster
                .registry_token(pb::RegistryTokenRequest {
                    namespace: namespace.unwrap_or_default(),
                    push,
                    ttl_secs: ttl.map_or(0, |d| d.as_std().as_secs()),
                })
                .await?
                .into_inner();
            let creds = legion_build::Credentials {
                username: resp.username.clone(),
                password: resp.token.clone(),
            };
            let saved_addr =
                legion_build::auth::save_credentials(&resp.address, &creds, authfile.as_deref())?;
            let _ = legion_build::auth::save_credentials(
                legion_api::registry::CLUSTER_REGISTRY,
                &creds,
                authfile.as_deref(),
            )?;
            println!(
                "logged in to cluster registry {} (saved to {})",
                resp.address,
                saved_addr.display()
            );
            let ca_path = match ca_out {
                Some(p) => Some(p),
                None if !resp.ca_pem.is_empty() => default_ca_path(),
                None => None,
            };
            if let Some(path) = ca_path
                && !resp.ca_pem.is_empty()
            {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                std::fs::write(&path, &resp.ca_pem)
                    .with_context(|| format!("writing {}", path.display()))?;
                println!("wrote cluster CA certificate to {}", path.display());
                println!(
                    "push with: legion local --cluster-registry {} --ca-cert {} push <image> local://<ns>/<name>:<tag>",
                    resp.address,
                    path.display()
                );
            }
            Ok(())
        }
    }
}

fn split_delete_ref(input: &str) -> anyhow::Result<(String, String)> {
    let trimmed = input.trim();
    let normalized = if trimmed.starts_with(legion_api::registry::LOCAL_SCHEME) {
        trimmed.to_owned()
    } else {
        format!("{}{trimmed}", legion_api::registry::LOCAL_SCHEME)
    };
    let parsed = parse_local_ref(&normalized).map_err(|e| anyhow::anyhow!(e))?;
    if let Some(d) = parsed.digest {
        return Ok((parsed.repository.to_owned(), d.to_owned()));
    }
    if let Some(t) = parsed.tag {
        return Ok((parsed.repository.to_owned(), t.to_owned()));
    }
    bail!("reference {input:?} must include a :tag or @sha256:... digest to delete")
}

fn short_digest(d: &str) -> String {
    if let Some(hex) = d.strip_prefix("sha256:") {
        let take = hex.len().min(12);
        format!("sha256:{}", &hex[..take])
    } else {
        d.to_owned()
    }
}

fn fmt_bytes(b: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let f = b as f64;
    if f >= GIB {
        format!("{:.2} GiB", f / GIB)
    } else if f >= MIB {
        format!("{:.1} MiB", f / MIB)
    } else if f >= KIB {
        format!("{:.1} KiB", f / KIB)
    } else {
        format!("{b} B")
    }
}

fn default_ca_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(".config").join("legion").join("registry-ca.pem"))
}
