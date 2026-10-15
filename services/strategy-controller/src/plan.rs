//! The pure core: given what the registry says should be running and what the
//! cluster already has, decide which Deployments to create and which to roll
//! onto a new image. No I/O, so every safety rule below is exhaustively testable
//! without a cluster.
//!
//! # The three rules, and why each exists
//!
//! **1. Create and update only — never delete.** A Deployment this controller
//! could delete is a Deployment that may be holding an open position, and
//! deleting it removes the process that would act on that position while the
//! position itself survives at the broker. There is no delete verb in the
//! controller's RBAC either, so this is enforced twice: a bug here cannot
//! become a deletion, because the API server would refuse it.
//!
//! **2. Only ever touch what it owns.** Every managed Deployment carries
//! [`MANAGED_BY_LABEL`]. A hand-written Deployment — which is how `bot-runtime`
//! is deployed today — is invisible to this controller and stays that way.
//! Without this, adopting the controller would silently take ownership of pods
//! a human deliberately configured.
//!
//! **3. Refuse an unsafe name; never mangle one.** A Kubernetes object name
//! must be a DNS-1123 label. Strategy ids come from the registry and are
//! arbitrary text, so the tempting move is to sanitize them — but sanitizing
//! maps many ids onto one name (`a_b`, `a.b` and `a b` all become `a-b`), and
//! two strategies sharing one Deployment means one of them silently does not
//! run, with a healthy-looking pod to prove it. Refusing is loud; mangling is
//! silent, and silence is the failure mode this whole ticket is about.

/// Marks a Deployment as this controller's to manage. Anything without it is
/// somebody else's and is never touched. See rule 2.
pub const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";
pub const MANAGED_BY_VALUE: &str = "strategy-controller";

/// Records which strategy a managed Deployment runs, so the mapping survives
/// without re-deriving it from the object name.
pub const STRATEGY_ID_LABEL: &str = "capybara.io/strategy-id";

/// Longest DNS-1123 label Kubernetes accepts.
const MAX_LABEL_LEN: usize = 63;

/// The prefix every managed Deployment's name carries.
const NAME_PREFIX: &str = "bot-runtime-";

/// Why a strategy id cannot become a Deployment name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameError {
    Empty,
    /// Too long once prefixed — reported with the length that would result.
    TooLong(usize),
    /// Holds a character a DNS-1123 label forbids.
    IllegalChar(char),
    /// A DNS-1123 label must start and end alphanumeric.
    BadBoundary,
}

impl std::fmt::Display for NameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NameError::Empty => write!(f, "strategy id is empty"),
            NameError::TooLong(n) => {
                write!(f, "name would be {n} chars, over the {MAX_LABEL_LEN} limit")
            }
            NameError::IllegalChar(c) => {
                write!(f, "illegal character {c:?} (DNS-1123 allows a-z, 0-9, '-')")
            }
            NameError::BadBoundary => write!(f, "must start and end with a letter or digit"),
        }
    }
}

/// The Deployment name for a strategy id, or why it cannot have one.
///
/// Deliberately validating rather than sanitizing — see rule 3 in the module
/// docs. An id that is not already a valid DNS-1123 label is refused, loudly,
/// and the operator renames the strategy.
pub fn deployment_name(strategy_id: &str) -> Result<String, NameError> {
    if strategy_id.is_empty() {
        return Err(NameError::Empty);
    }
    for c in strategy_id.chars() {
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(NameError::IllegalChar(c));
        }
    }
    let first = strategy_id.chars().next().expect("non-empty checked above");
    let last = strategy_id.chars().last().expect("non-empty checked above");
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return Err(NameError::BadBoundary);
    }
    let name = format!("{NAME_PREFIX}{strategy_id}");
    if name.len() > MAX_LABEL_LEN {
        return Err(NameError::TooLong(name.len()));
    }
    Ok(name)
}

/// One strategy that should have a runner, resolved to its Deployment name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub strategy_id: String,
    pub deployment_name: String,
}

/// A managed Deployment as the cluster currently has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub deployment_name: String,
    /// The first container's image, or `None` if the object carries none that
    /// can be read. Absent is treated as stale — see [`plan`].
    pub image: Option<String>,
    /// The ConfigMap its `envFrom` names, or `None` if it names none.
    pub config_map: Option<String>,
}

/// What a runner is built from: the anchor `bot-runtime` Deployment's image
/// and the ConfigMap its `envFrom` names.
///
/// **The ConfigMap name is read, not written down (BACKLOG `F-35`).**
/// kustomize names the generated ConfigMap `trading-config-<hash>` and
/// renames it on every config change; that is deliberate (see
/// `deploy/k8s/base/kustomization.yaml`). It rewrites every reference inside
/// the manifests, the anchor's included, but a runner is created here at
/// runtime, outside kustomize. Runners used to name the literal
/// `trading-config`, which kustomize never creates: a runner could not start,
/// or started on a ConfigMap left over from before the hash was turned on.
/// Copying the anchor's name, as the image is copied, keeps runners on the
/// live config. A config change renames it, and the runners roll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerTemplate {
    pub image: RunnerImage,
    /// `None` when the anchor cannot be read or names no ConfigMap. A runner
    /// is then created on [`FALLBACK_CONFIG_MAP`], and none is rolled.
    pub config_map: Option<String>,
}

/// The ConfigMap a runner names when the anchor's cannot be read: the
/// unhashed name, which only exists where something created it by hand.
pub const FALLBACK_CONFIG_MAP: &str = "trading-config";

impl RunnerTemplate {
    /// The ConfigMap a new runner names.
    pub fn config_map_for_create(&self) -> &str {
        self.config_map.as_deref().unwrap_or(FALLBACK_CONFIG_MAP)
    }
}

/// Where the runner image came from, which decides what may be done with it.
///
/// The distinction is load-bearing and exists only because of image
/// reconciliation. `k8s::runner_image` falls back to configured
/// `BOT_RUNTIME_IMAGE` when the anchor Deployment cannot be read, and that
/// default resolves nowhere in a Tilt-built cluster. Creating one runner from a
/// bad fallback costs one strategy; rolling every live bot onto it in a single
/// pass would stop all trading at once, triggered by nothing worse than a
/// transient API read failure. So the fallback may create, and may never update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerImage {
    /// Read from the anchor `bot-runtime` Deployment: a tag Tilt built and
    /// pushed. Safe to roll a running bot onto.
    Anchor(String),
    /// The configured fallback. Create-only, never a roll.
    Fallback(String),
}

impl RunnerImage {
    /// The image string, whatever its provenance. For creating a runner, where
    /// a questionable image still beats no runner at all.
    pub fn as_str(&self) -> &str {
        match self {
            RunnerImage::Anchor(s) | RunnerImage::Fallback(s) => s,
        }
    }

    /// The image, but only if it is safe to roll a *running* bot onto.
    pub fn rollable(&self) -> Option<&str> {
        match self {
            RunnerImage::Anchor(s) => Some(s),
            RunnerImage::Fallback(_) => None,
        }
    }
}

/// One runner whose image or ConfigMap has drifted from the anchor's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub wanted: Wanted,
    /// What it is on now, for the log. `None` when unreadable.
    pub from: Option<String>,
    pub to: String,
    /// The ConfigMap it names now, for the log.
    pub config_from: Option<String>,
    /// The anchor's ConfigMap, set on the runner with the image (`F-35`).
    /// `None` when the anchor names none: the runner's is then left alone.
    pub config_to: Option<String>,
}

/// What one reconcile pass decided.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Managed Deployments that do not exist yet and must be created.
    pub to_create: Vec<Wanted>,
    /// Present, but running an image other than the target. A subset of
    /// [`Plan::already_present`] — existing and up to date are different things.
    pub to_update: Vec<Update>,
    /// Already present and managed. Says nothing about which image it is on.
    pub already_present: Vec<Wanted>,
    /// Strategy ids that cannot be given a safe Deployment name.
    pub refused: Vec<(String, NameError)>,
}

/// Decide what to create, and what to roll onto the current image.
///
/// `active_ids` are strategies the registry says have an active version.
/// `existing_managed` are the Deployments already carrying
/// [`MANAGED_BY_LABEL`], each with the image it is on — the caller filters on
/// that label, so an *unmanaged*
/// Deployment with a colliding name is deliberately NOT in this set and will
/// surface as a create the API server then rejects. That is the intended
/// outcome: refusing to silently adopt something we do not own (rule 2).
///
/// Note what is absent: nothing is ever removed. A strategy that disappears
/// from `active_ids` keeps its Deployment and its pod idles — the decided
/// behaviour, and also why this function has no deletion concept to get wrong.
/// It is not rolled either: a runner outside the active set is nobody's business
/// until its strategy comes back.
///
/// `image` is the target every runner should be on. A [`RunnerImage::Fallback`]
/// creates but never updates; see that type for why. An existing Deployment
/// whose image cannot be read counts as drifted rather than as matching —
/// patching it is how it stops being ambiguous, and the alternative is a runner
/// that is silently exempt from reconciliation forever.
pub fn plan(
    active_ids: &[String],
    existing_managed: &[Existing],
    template: &RunnerTemplate,
) -> Plan {
    let image = &template.image;
    let mut out = Plan::default();
    for id in active_ids {
        let name = match deployment_name(id) {
            Ok(name) => name,
            Err(e) => {
                out.refused.push((id.clone(), e));
                continue;
            }
        };
        let w = Wanted {
            strategy_id: id.clone(),
            deployment_name: name,
        };
        let Some(found) = existing_managed
            .iter()
            .find(|e| e.deployment_name == w.deployment_name)
        else {
            out.to_create.push(w);
            continue;
        };
        if let Some(target) = image.rollable() {
            let config_drift = template
                .config_map
                .as_deref()
                .is_some_and(|cm| found.config_map.as_deref() != Some(cm));
            if found.image.as_deref() != Some(target) || config_drift {
                out.to_update.push(Update {
                    wanted: w.clone(),
                    from: found.image.clone(),
                    to: target.to_string(),
                    config_from: found.config_map.clone(),
                    config_to: template.config_map.clone(),
                });
            }
        }
        out.already_present.push(w);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_id_becomes_a_prefixed_deployment_name() {
        assert_eq!(
            deployment_name("btc-reversion-v1").unwrap(),
            "bot-runtime-btc-reversion-v1"
        );
        assert_eq!(deployment_name("abc123").unwrap(), "bot-runtime-abc123");
    }

    /// Rule 3. Each of these would sanitize onto a name that collides with
    /// another id, and a collision means two strategies share one Deployment
    /// while one of them silently never runs.
    #[test]
    fn an_unsafe_id_is_refused_not_sanitized() {
        for bad in ["a_b", "a.b", "a b", "A-B", "a/b", "a:b", "café"] {
            assert!(
                deployment_name(bad).is_err(),
                "{bad:?} must be refused, never mangled into a name"
            );
        }
        // The specific collision this prevents: three distinct ids a naive
        // sanitizer would map onto one Deployment.
        for id in ["a_b", "a.b", "a b"] {
            assert!(deployment_name(id).is_err());
        }
        assert_eq!(deployment_name("a-b").unwrap(), "bot-runtime-a-b");
    }

    #[test]
    fn boundaries_and_length_are_enforced() {
        assert_eq!(deployment_name(""), Err(NameError::Empty));
        assert_eq!(deployment_name("-lead"), Err(NameError::BadBoundary));
        assert_eq!(deployment_name("trail-"), Err(NameError::BadBoundary));
        // The 63-char ceiling is counted WITH the prefix -- the prefix is what
        // pushes a legal-looking id over the line, so it must be inside the
        // check rather than applied to the bare id.
        let long = "a".repeat(MAX_LABEL_LEN);
        assert!(matches!(
            deployment_name(&long),
            Err(NameError::TooLong(n)) if n == MAX_LABEL_LEN + NAME_PREFIX.len()
        ));
        let just_fits = "a".repeat(MAX_LABEL_LEN - NAME_PREFIX.len());
        assert!(deployment_name(&just_fits).is_ok());
    }

    /// core-api refuses a strategy brief whose lineage could not be deployed
    /// (`promotion::lineage::MAX_DEPLOYABLE_LEN`, DECISIONS 22). Pinned here so
    /// the two limits cannot drift apart.
    #[test]
    fn the_brief_lineage_limit_is_exactly_what_this_can_deploy() {
        let max = promotion::lineage::MAX_DEPLOYABLE_LEN;
        assert!(deployment_name(&"a".repeat(max)).is_ok());
        assert!(matches!(
            deployment_name(&"a".repeat(max + 1)),
            Err(NameError::TooLong(_))
        ));
    }

    #[test]
    fn missing_deployments_are_created_and_present_ones_are_left_alone() {
        let active = vec!["alpha".to_string(), "beta".to_string()];
        let existing = vec![on_image("bot-runtime-alpha", IMG)];
        let p = plan(&active, &existing, &anchor());

        assert_eq!(p.to_create.len(), 1);
        assert_eq!(p.to_create[0].strategy_id, "beta");
        assert_eq!(p.already_present.len(), 1);
        assert_eq!(p.already_present[0].strategy_id, "alpha");
        assert!(p.to_update.is_empty());
        assert!(p.refused.is_empty());
    }

    /// Rule 1, as a property: no input produces a removal, because the plan has
    /// no way to express one. A strategy dropping out of `active_ids` leaves
    /// its Deployment alone.
    #[test]
    fn a_strategy_leaving_the_active_set_is_never_removed() {
        let p = plan(&[], &[on_image("bot-runtime-alpha", IMG)], &anchor());
        assert_eq!(p, Plan::default(), "nothing to do, and nothing removed");
    }

    /// A refused id must not quietly vanish: it is reported, so the operator
    /// learns the strategy will never run rather than wondering why it is idle.
    #[test]
    fn a_refused_id_is_reported_and_creates_nothing() {
        let p = plan(&["ok".to_string(), "bad_id".to_string()], &[], &anchor());
        assert_eq!(p.to_create.len(), 1);
        assert_eq!(p.to_create[0].strategy_id, "ok");
        assert_eq!(p.refused.len(), 1);
        assert_eq!(p.refused[0].0, "bad_id");
    }

    /// Reconciling twice, with the first pass's result applied, is a no-op. A
    /// controller that re-created on every pass would restart trading pods on
    /// its poll interval.
    #[test]
    fn reconcile_is_idempotent() {
        let active = vec!["alpha".to_string()];
        let first = plan(&active, &[], &anchor());
        assert_eq!(first.to_create.len(), 1);

        let now_existing = vec![on_image("bot-runtime-alpha", IMG)];
        let second = plan(&active, &now_existing, &anchor());
        assert!(
            second.to_create.is_empty(),
            "a second pass must create nothing"
        );
        assert!(
            second.to_update.is_empty(),
            "a runner already on the target image must not be rolled"
        );
        assert_eq!(second.already_present.len(), 1);
    }

    const IMG: &str = "registry:5000/capybara_bot-runtime:tilt-newhash";
    const OLD: &str = "registry:5000/capybara_bot-runtime:tilt-oldhash";

    const CM: &str = "trading-config-newhash";

    fn anchor() -> RunnerTemplate {
        RunnerTemplate {
            image: RunnerImage::Anchor(IMG.to_string()),
            config_map: Some(CM.to_string()),
        }
    }

    fn on_image(name: &str, image: &str) -> Existing {
        Existing {
            deployment_name: name.to_string(),
            image: Some(image.to_string()),
            config_map: Some(CM.to_string()),
        }
    }

    /// F-35: a config change renames the anchor's ConfigMap. A runner on the
    /// old one is rolled onto it, with the image it already has.
    #[test]
    fn a_runner_on_a_superseded_config_map_is_rolled() {
        let mut runner = on_image("bot-runtime-alpha", IMG);
        runner.config_map = Some("trading-config-oldhash".to_string());
        let p = plan(&["alpha".to_string()], &[runner], &anchor());
        assert_eq!(p.to_update.len(), 1);
        let u = &p.to_update[0];
        assert_eq!(u.to, IMG);
        assert_eq!(u.config_from.as_deref(), Some("trading-config-oldhash"));
        assert_eq!(u.config_to.as_deref(), Some(CM));

        // The literal name runners used to carry is drift too.
        let mut legacy = on_image("bot-runtime-alpha", IMG);
        legacy.config_map = Some(FALLBACK_CONFIG_MAP.to_string());
        let p = plan(&["alpha".to_string()], &[legacy], &anchor());
        assert_eq!(p.to_update.len(), 1);
    }

    /// An anchor naming no ConfigMap rolls nothing on config alone, and a new
    /// runner falls back to the unhashed name.
    #[test]
    fn an_unknown_config_map_is_never_a_reason_to_roll() {
        let template = RunnerTemplate {
            image: RunnerImage::Anchor(IMG.to_string()),
            config_map: None,
        };
        let mut runner = on_image("bot-runtime-alpha", IMG);
        runner.config_map = Some("trading-config-oldhash".to_string());
        let p = plan(&["alpha".to_string()], &[runner], &template);
        assert!(p.to_update.is_empty());
        assert_eq!(template.config_map_for_create(), FALLBACK_CONFIG_MAP);
        assert_eq!(anchor().config_map_for_create(), CM);
    }

    /// The whole point of the feature: a runner left behind by a rebuild is
    /// brought forward without anyone deleting it by hand.
    #[test]
    fn a_runner_on_a_stale_image_is_scheduled_for_update() {
        let active = vec!["alpha".to_string()];
        let p = plan(&active, &[on_image("bot-runtime-alpha", OLD)], &anchor());

        assert!(p.to_create.is_empty());
        assert_eq!(p.to_update.len(), 1);
        assert_eq!(p.to_update[0].wanted.strategy_id, "alpha");
        assert_eq!(p.to_update[0].from.as_deref(), Some(OLD));
        assert_eq!(p.to_update[0].to, IMG);
    }

    /// The safety rule that makes per-pass reconciliation survivable.
    ///
    /// `runner_image` falls back to configuration when the anchor Deployment
    /// cannot be read, and that fallback is `capybara/bot-runtime:dev` — a name
    /// that resolves nowhere in a Tilt-built cluster. Creating one broken runner
    /// from it is a bad day; rolling EVERY live bot onto it in a single pass
    /// would stop all trading at once, from nothing worse than a transient API
    /// read failure. So a fallback image may create, and may never update.
    #[test]
    fn a_fallback_image_never_rolls_a_running_bot() {
        let active = vec!["alpha".to_string(), "beta".to_string()];
        let existing = vec![on_image("bot-runtime-alpha", OLD)];
        let fallback = RunnerTemplate {
            image: RunnerImage::Fallback("capybara/bot-runtime:dev".to_string()),
            config_map: None,
        };

        let p = plan(&active, &existing, &fallback);

        assert!(
            p.to_update.is_empty(),
            "a fallback image must never roll a running bot"
        );
        assert_eq!(
            p.to_create.len(),
            1,
            "but it may still create a missing one"
        );
        assert_eq!(p.to_create[0].strategy_id, "beta");
    }

    /// A managed Deployment we cannot read an image off is still ours, and
    /// patching it onto the target is how it stops being ambiguous.
    #[test]
    fn a_runner_with_no_readable_image_is_updated() {
        let existing = vec![Existing {
            deployment_name: "bot-runtime-alpha".to_string(),
            image: None,
            config_map: Some(CM.to_string()),
        }];
        let p = plan(&["alpha".to_string()], &existing, &anchor());

        assert_eq!(p.to_update.len(), 1);
        assert_eq!(p.to_update[0].from, None);
        assert_eq!(p.to_update[0].to, IMG);
    }

    /// Rule 1 still holds with updates in the mix: a strategy that leaves the
    /// active set is not removed — and is not rolled either. Its runner is
    /// nobody's business until it comes back.
    #[test]
    fn an_inactive_strategys_runner_is_neither_removed_nor_rolled() {
        let p = plan(&[], &[on_image("bot-runtime-alpha", OLD)], &anchor());
        assert!(p.to_create.is_empty());
        assert!(p.to_update.is_empty());
        assert!(p.already_present.is_empty());
    }

    /// Updating is idempotent for the same reason creating is: a pass that has
    /// already been applied plans nothing. Without this the controller would
    /// re-patch every 30s, and each patch that changes nothing is still a write
    /// the API server records.
    #[test]
    fn a_second_update_pass_plans_nothing() {
        let active = vec!["alpha".to_string()];
        let first = plan(&active, &[on_image("bot-runtime-alpha", OLD)], &anchor());
        assert_eq!(first.to_update.len(), 1);

        let after = vec![on_image("bot-runtime-alpha", &first.to_update[0].to)];
        let second = plan(&active, &after, &anchor());
        assert!(second.to_update.is_empty());
    }
}
