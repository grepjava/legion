//! What a namespace holds, and deleting a namespace with it.
//!
//! A Namespace's object holds only its settings (isolation, quota, what its
//! pods may do). Deleted alone while it held anything, it left its Services
//! running under the defaults: its quota lifted, its isolation and its
//! pods' allowances reset. So a Namespace is deleted only when empty, or
//! with what is in it, asked for (`legion delete namespace NS
//! --with-contents`, the console's "Delete with everything in it"): its
//! workloads first, so nothing uses its data any more, then what they used,
//! its Volumes once their tasks have gone and their nodes let go, and the
//! Namespace last. Copies kept elsewhere (Volume replicas, backups at a
//! target) stay.

use std::collections::BTreeMap;
use std::time::Duration;

use legion_api::Kind;
use legion_store::Store;
use tonic::{Code, Status};

/// The kinds a namespace's objects are deleted in, in that order: what
/// runs, then what it used, then its data. Tasks are not deleted: they go
/// with their Service or Job. A namespaced kind left out is caught by
/// `a_namespace_s_every_kind_is_deleted_with_it`.
pub(crate) const ORDER: [Kind; 12] = [
    Kind::GitRepo,
    Kind::LogSink,
    Kind::CronJob,
    Kind::Job,
    Kind::Service,
    Kind::Route,
    Kind::NetworkPolicy,
    Kind::Build,
    Kind::Config,
    Kind::Secret,
    Kind::RoleBinding,
    Kind::Volume,
];

/// How long the Volumes may stay in use once the workloads are deleted.
pub(crate) const VOLUMES_WAIT: Duration = Duration::from_secs(600);

/// What namespace `ns` holds, by kind, in [`ORDER`]: each kind's objects'
/// names. Tasks are not counted: they go with their owners.
pub(crate) fn contents(store: &Store, ns: &str) -> Result<Vec<(Kind, Vec<String>)>, Status> {
    let mut out = Vec::new();
    for kind in ORDER {
        let mut names: Vec<String> = store
            .list(kind, Some(ns))
            .map_err(|e| Status::internal(e.to_string()))?
            .objects
            .into_iter()
            .map(|o| o.metadata.name)
            .collect();
        if !names.is_empty() {
            names.sort();
            out.push((kind, names));
        }
    }
    Ok(out)
}

/// What a namespace holds, as people read it: `3 Services, 2 Volumes and
/// 1 Secret`.
pub(crate) fn summary(contents: &[(Kind, Vec<String>)]) -> String {
    let parts: Vec<String> = contents
        .iter()
        .map(|(kind, names)| {
            let n = names.len();
            let k = kind.as_str();
            if n == 1 {
                format!("1 {k}")
            } else {
                format!("{n} {}", plural(k))
            }
        })
        .collect();
    match parts.len() {
        0 => "nothing".into(),
        1 => parts[0].clone(),
        n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
    }
}

fn plural(kind: &str) -> String {
    if kind.ends_with('y') && !kind.ends_with("ey") {
        format!("{}ies", &kind[..kind.len() - 1])
    } else if kind.ends_with('s') || kind.ends_with("ch") {
        format!("{kind}es")
    } else {
        format!("{kind}s")
    }
}

/// Why namespace `ns` is not deleted on its own: what it holds.
pub(crate) fn refusal(ns: &str, contents: &[(Kind, Vec<String>)]) -> Status {
    Status::failed_precondition(format!(
        "namespace {ns} holds {}: delete what is in it first, or delete it with its contents \
         (legion delete namespace {ns} --with-contents; in the console, Delete with everything in it)",
        summary(contents)
    ))
}

/// Whether a delete that failed so may succeed later: a Volume still used,
/// or still held by its node.
pub(crate) fn wait_for(e: &Status) -> bool {
    e.code() == Code::FailedPrecondition
}

/// What is left of namespace `ns` that keeps it from going, by kind, with
/// its Tasks: the Volumes wait for them.
pub(crate) fn left(store: &Store, ns: &str) -> Result<BTreeMap<Kind, usize>, Status> {
    let mut out: BTreeMap<Kind, usize> = contents(store, ns)?
        .into_iter()
        .map(|(k, names)| (k, names.len()))
        .collect();
    let tasks = store
        .list(Kind::Task, Some(ns))
        .map_err(|e| Status::internal(e.to_string()))?
        .objects
        .len();
    if tasks > 0 {
        out.insert(Kind::Task, tasks);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_namespace_holds_reads_as_people_say_it() {
        let c = |k: Kind, n: usize| (k, (0..n).map(|i| format!("o{i}")).collect::<Vec<_>>());
        assert_eq!(summary(&[]), "nothing");
        assert_eq!(summary(&[c(Kind::Secret, 1)]), "1 Secret");
        assert_eq!(
            summary(&[c(Kind::Service, 3), c(Kind::Volume, 2), c(Kind::Secret, 1)]),
            "3 Services, 2 Volumes and 1 Secret"
        );
        assert_eq!(
            summary(&[c(Kind::NetworkPolicy, 2), c(Kind::RoleBinding, 1)]),
            "2 NetworkPolicies and 1 RoleBinding"
        );
    }

    #[test]
    fn a_namespace_s_every_kind_is_deleted_with_it() {
        let namespaced: Vec<Kind> = Kind::ALL
            .into_iter()
            .filter(|k| !k.is_cluster_scoped() && *k != Kind::Task)
            .collect();
        for k in &namespaced {
            assert!(ORDER.contains(k), "{k:?} is not deleted with its namespace");
        }
        assert_eq!(ORDER.len(), namespaced.len());
        // What runs goes before what it uses; the data last.
        let at = |k: Kind| ORDER.iter().position(|x| *x == k).unwrap();
        assert!(at(Kind::Service) < at(Kind::Secret));
        assert!(at(Kind::CronJob) < at(Kind::Job));
        assert_eq!(*ORDER.last().unwrap(), Kind::Volume);
    }
}
