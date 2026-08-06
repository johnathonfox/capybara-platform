//! The Kubernetes shell: list what this controller manages, and create what is
//! missing.
//!
//! **There is no delete function in this module, and that absence is
//! load-bearing.** A Deployment this controller could delete may be running a
//! bot that holds an open position; deleting it removes the process that would
//! act on that position while the position survives at the broker. The RBAC
//! grants no `delete` verb either, so the guarantee holds even if someone later
//! adds a call here — the API server refuses it. Two independent enforcements,
//! because one of them is a line of code somebody can change.

use k8s_openapi::api::apps::v1::Deployment;
use kube::api::{Api, ListParams, PostParams};
use kube::Client;
use serde_json::json;

use crate::plan::{Wanted, MANAGED_BY_LABEL, MANAGED_BY_VALUE, STRATEGY_ID_LABEL};

/// The namespace this controller operates in.
///
/// Read from the ServiceAccount projection first — a pod always knows its own
/// namespace, and relying on a hardcoded default risks reconciling into the
/// wrong one.
pub fn namespace() -> String {
    std::fs::read_to_string("/var/run/secrets/kubernetes.io/serviceaccount/namespace")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| common::config::env_or("NAMESPACE", "trading"))
}

/// Names of the Deployments this controller manages.
///
/// Filtered server-side on [`MANAGED_BY_LABEL`], so a hand-written Deployment is
/// never in the result and never becomes this controller's to touch. Today's
/// `bot-runtime` Deployment is exactly that case: it carries no such label and
/// stays entirely outside this loop.
pub async fn list_managed(client: &Client, ns: &str) -> Result<Vec<String>, kube::Error> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    let lp = ListParams::default().labels(&format!("{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}"));
    let list = api.list(&lp).await?;
    Ok(list
        .items
        .into_iter()
        .filter_map(|d| d.metadata.name)
        .collect())
}

/// The Deployment spec for one strategy's runner.
///
/// Mirrors the hand-written `bot-runtime` Deployment in
/// `deploy/k8s/base/services.yaml`: same image, same `envFrom`, same probes and
/// resources. The only per-strategy difference is `STRATEGY_ID` — which is the
/// whole point, since the pointer selects the version and this selects
/// existence.
pub fn deployment_spec(w: &Wanted, image: &str, poll_secs: &str) -> Deployment {
    let manifest = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": w.deployment_name,
            "labels": {
                "app": w.deployment_name,
                MANAGED_BY_LABEL: MANAGED_BY_VALUE,
                STRATEGY_ID_LABEL: w.strategy_id,
            }
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": w.deployment_name } },
            "template": {
                "metadata": {
                    "labels": {
                        "app": w.deployment_name,
                        MANAGED_BY_LABEL: MANAGED_BY_VALUE,
                        STRATEGY_ID_LABEL: w.strategy_id,
                    }
                },
                "spec": {
                    "containers": [{
                        "name": "bot-runtime",
                        "image": image,
                        "ports": [{ "containerPort": 8080, "name": "http" }],
                        "envFrom": [
                            { "configMapRef": { "name": "trading-config" } },
                            { "secretRef": { "name": "trading-secrets", "optional": true } }
                        ],
                        "env": [
                            { "name": "STRATEGY_ID", "value": w.strategy_id },
                            { "name": "ACTIVE_POLL_SECS", "value": poll_secs }
                        ],
                        "livenessProbe": {
                            "httpGet": { "path": "/healthz", "port": "http" },
                            "initialDelaySeconds": 3,
                            "periodSeconds": 10
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/readyz", "port": "http" },
                            "periodSeconds": 10
                        },
                        "resources": {
                            "requests": { "cpu": "25m", "memory": "32Mi" },
                            "limits": { "cpu": "1", "memory": "256Mi" }
                        }
                    }]
                }
            }
        }
    });
    serde_json::from_value(manifest).expect("the manifest above is a valid Deployment")
}

/// Create one runner. An `AlreadyExists` conflict is success, not failure — two
/// controller replicas racing, or a list that went stale between read and
/// write, both land here and both mean the Deployment now exists.
pub async fn create(
    client: &Client,
    ns: &str,
    w: &Wanted,
    image: &str,
    poll_secs: &str,
) -> Result<bool, kube::Error> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    match api
        .create(
            &PostParams::default(),
            &deployment_spec(w, image, poll_secs),
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted() -> Wanted {
        Wanted {
            strategy_id: "btc-reversion-v1".to_string(),
            deployment_name: "bot-runtime-btc-reversion-v1".to_string(),
        }
    }

    /// The spec must carry the managed-by label, or the next `list_managed`
    /// will not see it and the controller will try to create it again forever.
    #[test]
    fn a_created_deployment_is_labelled_as_managed() {
        let d = deployment_spec(&wanted(), "capybara/bot-runtime:dev", "30");
        let labels = d.metadata.labels.expect("labels");
        assert_eq!(labels.get(MANAGED_BY_LABEL).unwrap(), MANAGED_BY_VALUE);
        assert_eq!(labels.get(STRATEGY_ID_LABEL).unwrap(), "btc-reversion-v1");
    }

    /// STRATEGY_ID is the only thing that makes one runner different from
    /// another. Templated wrong, every Deployment would run the same strategy
    /// and the extras would silently duplicate its orders.
    #[test]
    fn the_strategy_id_reaches_the_container_env() {
        let d = deployment_spec(&wanted(), "img:1", "45");
        let spec = d.spec.expect("spec");
        let c = &spec.template.spec.expect("pod spec").containers[0];
        let env = c.env.clone().expect("env");
        let get = |k: &str| {
            env.iter()
                .find(|e| e.name == k)
                .and_then(|e| e.value.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("STRATEGY_ID"), "btc-reversion-v1");
        assert_eq!(get("ACTIVE_POLL_SECS"), "45");
        assert_eq!(c.image.as_deref(), Some("img:1"));
    }

    /// The pod template's labels must match the selector, or the API server
    /// rejects the Deployment at create time.
    #[test]
    fn the_selector_matches_the_pod_template_labels() {
        let d = deployment_spec(&wanted(), "img:1", "30");
        let spec = d.spec.expect("spec");
        let selector = spec.selector.match_labels.expect("matchLabels");
        let tmpl = spec
            .template
            .metadata
            .expect("tmpl meta")
            .labels
            .expect("l");
        for (k, v) in selector {
            assert_eq!(tmpl.get(&k), Some(&v), "selector key {k} must match");
        }
    }
}
