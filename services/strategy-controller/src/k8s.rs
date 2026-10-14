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
use kube::api::{Api, ListParams, Patch, PatchParams, PostParams};
use kube::Client;
use serde_json::json;

use crate::plan::{
    Existing, RunnerImage, RunnerTemplate, Wanted, MANAGED_BY_LABEL, MANAGED_BY_VALUE,
    STRATEGY_ID_LABEL,
};

/// The container name inside every runner Deployment. The strategic-merge patch
/// in [`update_image`] uses it as the merge key, so it must match what
/// [`deployment_spec`] writes.
const RUNNER_CONTAINER: &str = "bot-runtime";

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

/// The Deployments this controller manages, with the image each is on.
///
/// Filtered server-side on [`MANAGED_BY_LABEL`], so a hand-written Deployment is
/// never in the result and never becomes this controller's to touch. The anchor
/// `bot-runtime` Deployment is exactly that case: it carries no such label and
/// stays entirely outside this loop.
///
/// The image comes back with the name because reconciliation compares it every
/// pass; fetching names and then re-reading each object would be two round trips
/// for data one `list` already returned.
pub async fn list_managed(client: &Client, ns: &str) -> Result<Vec<Existing>, kube::Error> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    let lp = ListParams::default().labels(&format!("{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}"));
    let list = api.list(&lp).await?;
    Ok(list
        .items
        .into_iter()
        .filter_map(|d| {
            let image = image_of(&d);
            let config_map = config_map_of(&d);
            d.metadata.name.map(|deployment_name| Existing {
                deployment_name,
                image,
                config_map,
            })
        })
        .collect())
}

/// The Deployment this controller copies its runner image from.
///
/// Not a strategy runner — the hand-written one in
/// `deploy/k8s/base/services.yaml`, which carries no `managed-by` label and so
/// stays outside [`list_managed`].
const IMAGE_SOURCE_DEPLOYMENT: &str = "bot-runtime";

/// The first container's image on a Deployment, if it has one.
///
/// Split out from [`runner_image`] purely so it can be tested: the API call
/// around it needs a live cluster, while this — the part that can silently
/// return `None` and send every runner to the unpullable fallback — needs no
/// cluster at all.
///
/// An empty string is treated as absent. Kubernetes will accept `image: ""` on
/// a spec, and propagating it would produce a runner Deployment that fails in a
/// stranger way than the fallback does.
fn image_of(d: &Deployment) -> Option<String> {
    d.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .containers
        .first()?
        .image
        .clone()
        .filter(|i| !i.is_empty())
}

/// The ConfigMap the first container's `envFrom` names, if any (`F-35`).
///
/// On the anchor this is `trading-config-<hash>`: kustomize rewrote the
/// reference when it generated the ConfigMap. On a runner it is whatever the
/// controller wrote there last. An empty name is treated as absent.
fn config_map_of(d: &Deployment) -> Option<String> {
    d.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .containers
        .first()?
        .env_from
        .as_ref()?
        .iter()
        .find_map(|e| e.config_map_ref.as_ref().map(|c| c.name.clone()))
        .filter(|n| !n.is_empty())
}

/// What a new runner is built from: the anchor's image (see below) and the
/// ConfigMap its `envFrom` names (see [`crate::plan::RunnerTemplate`]).
pub async fn runner_template(client: &Client, ns: &str, fallback: &str) -> RunnerTemplate {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    let anchor = api.get(IMAGE_SOURCE_DEPLOYMENT).await.ok();
    let config_map = anchor.as_ref().and_then(config_map_of);
    if config_map.is_none() {
        tracing::warn!(
            deployment = IMAGE_SOURCE_DEPLOYMENT,
            namespace = %ns,
            fallback = crate::plan::FALLBACK_CONFIG_MAP,
            "could not read the runner ConfigMap from the bot-runtime Deployment; \
             a new runner names the unhashed fallback, which kustomize never creates, \
             and no running bot is rolled onto a new config"
        );
    }
    RunnerTemplate {
        image: runner_image_from(anchor.as_ref(), ns, fallback),
        config_map,
    }
}

/// The image a new runner should be created with: whatever the `bot-runtime`
/// Deployment carries in its `image` field.
///
/// That Deployment is scaled to zero as of 2026-08-17 and now exists *only* to
/// hold this field — see the comment on it in `deploy/k8s/base/services.yaml`
/// before deleting it. Reading a spec needs no pod, so scaling it down cost this
/// lookup nothing except the incidental guarantee noted at the end.
///
/// Read from the cluster rather than taken from config, because config was
/// wrong and could not have been right. `BOT_RUNTIME_IMAGE` defaults to
/// `capybara/bot-runtime:dev`, and **that name resolves nowhere**: Tilt rewrites
/// image *fields* on Deployments, not image *values* held in environment
/// variables, so the real bot-runtime Deployment got
/// `k3d-capybara-registry:5000/capybara_bot-runtime:tilt-<hash>` while this
/// controller was still handed `capybara/bot-runtime:dev` — absent from the
/// registry, absent from every node, absent from Docker Hub. Any runner it
/// created would have gone straight to ImagePullBackOff.
///
/// It stayed invisible because the strategy registry is empty in every
/// environment that has run this controller, so the create path is never
/// reached and R-BL6's "cluster-verified" only ever covered an idle loop.
///
/// Hardcoding the right value was never an option either: Tilt's tags are
/// content-hashed per build, so any literal goes stale on the next rebuild.
/// Copying from the Deployment is self-correcting — Tilt only ever writes a tag
/// it has just built and pushed.
///
/// One guarantee was lost when that Deployment went to zero replicas: while it
/// ran a pod, its image was proven pullable *by that pod existing*. Now the tag
/// is only known-pushed, not known-pulled. The gap is narrow (Tilt pushes before
/// it rewrites the field) but it is real, and a runner stuck in ImagePullBackOff
/// is where it would show up.
///
/// Falls back to `fallback` (the configured value) when the Deployment is
/// missing or has no containers, which is the right shape for a deployment that
/// runs runners without a template bot-runtime. It is logged loudly, because
/// that path lands on exactly the unresolvable default described above.
fn runner_image_from(anchor: Option<&Deployment>, ns: &str, fallback: &str) -> RunnerImage {
    match anchor.and_then(image_of) {
        Some(image) => RunnerImage::Anchor(image),
        None => {
            tracing::warn!(
                deployment = IMAGE_SOURCE_DEPLOYMENT,
                namespace = %ns,
                fallback = %fallback,
                "could not read a runner image from the bot-runtime Deployment; \
                 falling back to configuration, which may not be pullable in this cluster. \
                 Running bots will NOT be rolled onto it"
            );
            RunnerImage::Fallback(fallback.to_string())
        }
    }
}

/// Roll one existing runner onto a new image.
///
/// A strategic-merge patch keyed on the container name, which is what
/// `kubectl set image` sends: it replaces one field and leaves everything else
/// on the object — labels, env, probes — untouched. A server-side apply of the
/// same fragment would instead contest ownership of the whole spec.
///
/// This is the only write in the platform that restarts a running trading bot,
/// so the Deployment it targets uses `Recreate` (see [`deployment_spec`]): the
/// old pod is gone before the new one starts, and two instances of one strategy
/// never evaluate the same bar.
pub async fn update_image(
    client: &Client,
    ns: &str,
    deployment_name: &str,
    image: &str,
    config_map: Option<&str>,
) -> Result<(), kube::Error> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    api.patch(
        deployment_name,
        &PatchParams::default(),
        &Patch::Strategic(roll_patch(image, config_map)),
    )
    .await?;
    Ok(())
}

/// The patch body [`update_image`] sends. Split out so its shape is testable
/// without a cluster — a patch that misses the container merge key would append
/// a second container rather than edit the one that exists.
///
/// It carries `strategy` as well as the image, and that is not incidental.
/// Runners created before this existed carry the default `RollingUpdate`, so
/// patching only the image would roll the very first one the two-pod way — the
/// exact case `Recreate` exists to prevent, on the exact pods that have been
/// running longest. `rollingUpdate: null` deletes the sibling field, which the
/// API server rejects the change without.
///
/// With `config_map` (`F-35`) it also sets `envFrom` to the anchor's
/// ConfigMap. `envFrom` has no merge key, so a strategic merge replaces the
/// list whole, which is why the secret is listed again here.
fn roll_patch(image: &str, config_map: Option<&str>) -> serde_json::Value {
    let mut container = json!({
        "name": RUNNER_CONTAINER,
        "image": image,
    });
    if let Some(cm) = config_map {
        container["envFrom"] = env_from(cm);
    }
    json!({
        "spec": {
            "strategy": { "type": "Recreate", "rollingUpdate": null },
            "template": { "spec": { "containers": [container] }}
        }
    })
}

/// A runner's `envFrom`: the config, then the secrets (a later source wins,
/// as on every other workload).
fn env_from(config_map: &str) -> serde_json::Value {
    json!([
        { "configMapRef": { "name": config_map } },
        { "secretRef": { "name": "trading-secrets", "optional": true } }
    ])
}

/// The Deployment spec for one strategy's runner.
///
/// Mirrors the anchor `bot-runtime` Deployment in
/// `deploy/k8s/base/services.yaml`: same image, same `envFrom`, same probes and
/// resources. The only per-strategy difference is `STRATEGY_ID` — which is the
/// whole point, since the pointer selects the version and this selects
/// existence.
///
/// **`strategy: Recreate`, not the default.** A Deployment with `replicas: 1`
/// rolls by default with `maxSurge: 25%`, which rounds *up* to one: Kubernetes
/// starts the replacement pod and waits for it to pass readiness before killing
/// the old one. For a stateless service that is the point; for a trading bot it
/// means two processes running the same strategy, reading the same bars, each
/// able to submit an order, for as long as the new pod takes to become ready.
/// `Recreate` trades a few seconds of downtime — irrelevant to a bot on a 1h
/// timeframe — for the guarantee that a strategy never runs twice at once. This
/// only became reachable when image reconciliation started rolling live runners.
pub fn deployment_spec(w: &Wanted, image: &str, config_map: &str, poll_secs: &str) -> Deployment {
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
            "strategy": { "type": "Recreate" },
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
                        "envFrom": env_from(config_map),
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
    config_map: &str,
    poll_secs: &str,
) -> Result<bool, kube::Error> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), ns);
    match api
        .create(
            &PostParams::default(),
            &deployment_spec(w, image, config_map, poll_secs),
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

    /// A Deployment carrying exactly one container image, built the way
    /// `deployment_spec` builds one so the shape is the real thing.
    fn deployment_with_image(image: serde_json::Value) -> Deployment {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "bot-runtime" },
            "spec": {
                "selector": { "matchLabels": { "app": "bot-runtime" } },
                "template": {
                    "metadata": { "labels": { "app": "bot-runtime" } },
                    "spec": { "containers": [{ "name": "bot-runtime", "image": image }] }
                }
            }
        }))
        .expect("fixture is a valid Deployment")
    }

    /// The case the whole change exists for: Tilt rewrote the Deployment's
    /// image field to a registry-qualified, content-hashed tag, and that — not
    /// the `capybara/bot-runtime:dev` in configuration — is what a runner must
    /// be created with.
    #[test]
    fn the_tilt_rewritten_image_is_what_gets_copied() {
        let d = deployment_with_image(serde_json::json!(
            "k3d-capybara-registry:5000/capybara_bot-runtime:tilt-f0f4060c3b27805a"
        ));
        assert_eq!(
            image_of(&d).as_deref(),
            Some("k3d-capybara-registry:5000/capybara_bot-runtime:tilt-f0f4060c3b27805a")
        );
    }

    /// `image: ""` is absent, not an image. Propagating it would build a runner
    /// that fails more obscurely than the fallback does.
    #[test]
    fn an_empty_image_counts_as_absent() {
        assert!(image_of(&deployment_with_image(serde_json::json!(""))).is_none());
    }

    #[test]
    fn a_deployment_with_no_containers_yields_no_image() {
        let d: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "bot-runtime" },
            "spec": {
                "selector": { "matchLabels": { "app": "bot-runtime" } },
                "template": {
                    "metadata": { "labels": { "app": "bot-runtime" } },
                    "spec": { "containers": [] }
                }
            }
        }))
        .unwrap();
        assert!(image_of(&d).is_none());
    }

    #[test]
    fn a_deployment_with_no_spec_yields_no_image() {
        let d: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "bot-runtime" }
        }))
        .unwrap();
        assert!(image_of(&d).is_none());
    }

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
        let d = deployment_spec(
            &wanted(),
            "capybara/bot-runtime:dev",
            "trading-config-abc",
            "30",
        );
        let labels = d.metadata.labels.expect("labels");
        assert_eq!(labels.get(MANAGED_BY_LABEL).unwrap(), MANAGED_BY_VALUE);
        assert_eq!(labels.get(STRATEGY_ID_LABEL).unwrap(), "btc-reversion-v1");
    }

    /// STRATEGY_ID is the only thing that makes one runner different from
    /// another. Templated wrong, every Deployment would run the same strategy
    /// and the extras would silently duplicate its orders.
    #[test]
    fn the_strategy_id_reaches_the_container_env() {
        let d = deployment_spec(&wanted(), "img:1", "trading-config-abc", "45");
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
        let d = deployment_spec(&wanted(), "img:1", "trading-config-abc", "30");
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

    /// The guarantee that makes rolling a live bot acceptable at all.
    ///
    /// With the default `RollingUpdate`, `maxSurge: 25%` rounds up to 1 on a
    /// single-replica Deployment: the replacement pod starts and must pass
    /// readiness before the old one is killed. Two processes would then be
    /// running the same strategy over the same bars, each able to submit.
    #[test]
    fn a_created_runner_never_runs_two_bots_at_once() {
        let d = deployment_spec(&wanted(), "img:1", "trading-config-abc", "30");
        let strategy = d.spec.expect("spec").strategy.expect("strategy");
        assert_eq!(strategy.type_.as_deref(), Some("Recreate"));
        assert!(
            strategy.rolling_update.is_none(),
            "Recreate and rollingUpdate together are rejected by the API server"
        );
    }

    /// A strategic-merge patch merges a container list on the `name` key. Get
    /// the name wrong and the patch does not edit the runner container — it
    /// APPENDS a second one, producing a two-container pod where the new image
    /// runs beside the old.
    #[test]
    fn the_roll_patch_edits_the_existing_container_rather_than_adding_one() {
        let patch = roll_patch("img:2", None);
        let containers = patch["spec"]["template"]["spec"]["containers"]
            .as_array()
            .expect("containers array");
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0]["name"], RUNNER_CONTAINER);
        assert_eq!(containers[0]["image"], "img:2");

        // The merge key has to be the name `deployment_spec` actually writes,
        // so these two must never drift apart.
        let created = deployment_spec(&wanted(), "img:1", "trading-config-abc", "30");
        let name = created
            .spec
            .expect("spec")
            .template
            .spec
            .expect("pod")
            .containers[0]
            .name
            .clone();
        assert_eq!(name, RUNNER_CONTAINER);
    }

    /// F-35: a runner names the anchor's hashed ConfigMap, never the literal
    /// `trading-config` kustomize does not create.
    #[test]
    fn a_runner_names_the_config_map_it_is_given_and_the_secret_after_it() {
        let d = deployment_spec(&wanted(), "img:1", "trading-config-abc", "30");
        let env_from = d.spec.expect("spec").template.spec.expect("pod").containers[0]
            .env_from
            .clone()
            .expect("envFrom");
        assert_eq!(
            env_from[0].config_map_ref.as_ref().map(|c| c.name.as_str()),
            Some("trading-config-abc")
        );
        assert_eq!(
            env_from[1].secret_ref.as_ref().map(|s| s.name.as_str()),
            Some("trading-secrets")
        );
    }

    /// The anchor's name is read off its `envFrom`, as kustomize rendered it.
    #[test]
    fn the_config_map_is_read_off_the_anchor() {
        let mut d = deployment_with_image(serde_json::json!("img:1"));
        assert_eq!(config_map_of(&d), None);
        d.spec
            .as_mut()
            .unwrap()
            .template
            .spec
            .as_mut()
            .unwrap()
            .containers[0]
            .env_from = serde_json::from_value(env_from("trading-config-b5kbmdb9hm")).unwrap();
        assert_eq!(
            config_map_of(&d).as_deref(),
            Some("trading-config-b5kbmdb9hm")
        );
    }

    /// A roll with a ConfigMap replaces `envFrom` whole, secret included; one
    /// without leaves it alone.
    #[test]
    fn the_roll_patch_carries_the_config_map_when_given() {
        let patch = roll_patch("img:2", Some("trading-config-new"));
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            c["envFrom"][0]["configMapRef"]["name"],
            "trading-config-new"
        );
        assert_eq!(c["envFrom"][1]["secretRef"]["name"], "trading-secrets");
        assert!(
            roll_patch("img:2", None)["spec"]["template"]["spec"]["containers"][0]
                .get("envFrom")
                .is_none()
        );
    }

    /// Runners created before `Recreate` existed carry `RollingUpdate`, and the
    /// first roll is precisely the one that must not run two bots. The patch
    /// therefore corrects the strategy as well as the image — and must clear
    /// `rollingUpdate`, which the API server rejects alongside `Recreate`.
    #[test]
    fn the_roll_patch_also_migrates_an_older_runner_off_rolling_update() {
        let patch = roll_patch("img:2", None);
        assert_eq!(patch["spec"]["strategy"]["type"], "Recreate");
        // `patch[...]["rollingUpdate"].is_null()` would also hold for a key
        // that is simply ABSENT, and absent does not delete anything. The key
        // must be present AND null, so look it up rather than index it.
        assert_eq!(
            patch["spec"]["strategy"].get("rollingUpdate"),
            Some(&serde_json::Value::Null),
            "an explicit null is what deletes the field in a strategic merge"
        );
    }
}
