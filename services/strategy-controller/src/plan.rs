//! The pure core: given what the registry says should be running and what the
//! cluster already has, decide which Deployments to create. No I/O, so every
//! safety rule below is exhaustively testable without a cluster.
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

/// What one reconcile pass decided.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Managed Deployments that do not exist yet and must be created.
    pub to_create: Vec<Wanted>,
    /// Already present and managed — nothing to do.
    pub already_present: Vec<Wanted>,
    /// Strategy ids that cannot be given a safe Deployment name.
    pub refused: Vec<(String, NameError)>,
}

/// Decide what to create.
///
/// `active_ids` are strategies the registry says have an active version.
/// `existing_managed` are the names of Deployments already carrying
/// [`MANAGED_BY_LABEL`] — the caller filters on that label, so an *unmanaged*
/// Deployment with a colliding name is deliberately NOT in this set and will
/// surface as a create the API server then rejects. That is the intended
/// outcome: refusing to silently adopt something we do not own (rule 2).
///
/// Note what is absent: nothing is ever removed. A strategy that disappears
/// from `active_ids` keeps its Deployment and its pod idles — the decided
/// behaviour, and also why this function has no deletion concept to get wrong.
pub fn plan(active_ids: &[String], existing_managed: &[String]) -> Plan {
    let mut out = Plan::default();
    for id in active_ids {
        match deployment_name(id) {
            Ok(name) => {
                let w = Wanted {
                    strategy_id: id.clone(),
                    deployment_name: name,
                };
                if existing_managed.contains(&w.deployment_name) {
                    out.already_present.push(w);
                } else {
                    out.to_create.push(w);
                }
            }
            Err(e) => out.refused.push((id.clone(), e)),
        }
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

    #[test]
    fn missing_deployments_are_created_and_present_ones_are_left_alone() {
        let active = vec!["alpha".to_string(), "beta".to_string()];
        let existing = vec!["bot-runtime-alpha".to_string()];
        let p = plan(&active, &existing);

        assert_eq!(p.to_create.len(), 1);
        assert_eq!(p.to_create[0].strategy_id, "beta");
        assert_eq!(p.already_present.len(), 1);
        assert_eq!(p.already_present[0].strategy_id, "alpha");
        assert!(p.refused.is_empty());
    }

    /// Rule 1, as a property: no input produces a removal, because the plan has
    /// no way to express one. A strategy dropping out of `active_ids` leaves
    /// its Deployment alone.
    #[test]
    fn a_strategy_leaving_the_active_set_is_never_removed() {
        let p = plan(&[], &["bot-runtime-alpha".to_string()]);
        assert_eq!(p, Plan::default(), "nothing to do, and nothing removed");
    }

    /// A refused id must not quietly vanish: it is reported, so the operator
    /// learns the strategy will never run rather than wondering why it is idle.
    #[test]
    fn a_refused_id_is_reported_and_creates_nothing() {
        let p = plan(&["ok".to_string(), "bad_id".to_string()], &[]);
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
        let first = plan(&active, &[]);
        assert_eq!(first.to_create.len(), 1);

        let now_existing: Vec<String> = first
            .to_create
            .iter()
            .map(|w| w.deployment_name.clone())
            .collect();
        let second = plan(&active, &now_existing);
        assert!(
            second.to_create.is_empty(),
            "a second pass must create nothing"
        );
        assert_eq!(second.already_present.len(), 1);
    }
}
