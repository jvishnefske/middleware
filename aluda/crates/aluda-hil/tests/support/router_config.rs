//! The test router's configuration, **derived from middleware's own**
//! `deploy/zenoh/mtls/zenohd.json5` rather than written fresh.
//!
//! Why derive: that file is the mesh router an operator actually meets —
//! `tls/0.0.0.0:7447`, `enable_mtls: true`, certificates at
//! `/etc/mesh/tls/{ca,cert,key}`, `access_control` with
//! `default_permission: "deny"` and subjects pinned by client certificate
//! CN. A config written here would drift from it, and then a green C6 run
//! would prove that aluda agrees with aluda. Two substitutions are made:
//!
//! 1. the two client CNs become this rig's own (the rig mints a fresh node
//!    id per run, so its CNs cannot be the file's);
//! 2. two rules are **added** for the plant loop's keys, because the
//!    shipped ACL has no rule that lets a `tool-*` subject *publish* at all
//!    — its `tool-receive` rule is egress `put` only. The C6 plant loop has
//!    to publish `app/robot/pose` and `app/robot/goal`, so any router that
//!    could run C6 has to allow that; the rig allows it for `app/robot/**`
//!    and nothing else, and does not widen `@mw/node/**` by one key.
//!
//! # Drift, and why it is loud
//!
//! A substitution that silently misses is the worst possible outcome: the
//! router completes the TLS handshake, matches no subject, and denies every
//! key — which looks exactly like a broken deploy and nothing like a
//! broken config (`docs/fleet-rung.md` §6). So every anchor
//! [`derive`] relies on is checked, and a missing one is an error naming
//! the anchor and the file.
//!
//! The anchors are matched by *prefix* rather than by the exact CN strings,
//! because the two middleware checkouts this rig may run against do not
//! agree on them: `main` currently carries `kd240-0a1b2c3d4e5f6071` and an
//! older checkout carries `kd240-ci`. Requiring one exact string would make
//! the rig fail against a perfectly good router config.

/// The ACL subject prefixes the file must pin, and the rig substitutes.
pub const SUBJECT_PREFIXES: [&str; 2] = ["kd240-", "tool-"];

/// The rule ids the rig adds, and names in both policies.
pub const RIG_RULES: [&str; 2] = ["aluda-c6-plant-ingress", "aluda-c6-plant-egress"];

/// The key space the added rules cover.
pub const PLANT_KEYS: &str = "app/robot/**";

/// Where [`derive`] expects to find the policies' rule lists.
const POLICY_ANCHORS: [&str; 2] = ["rules: [\"kd-announce\"", "rules: [\"tool-query\""];

/// Where the added rules are inserted.
const RULES_ANCHOR: &str = "rules: [\n";

/// What went wrong deriving the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift(pub String);

impl std::fmt::Display for Drift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Replaces the quoted value following `cert_common_names: ["` + `prefix`
/// with `cn`.
fn substitute_cn(text: &str, prefix: &str, cn: &str) -> Result<String, Drift> {
    let needle = format!("cert_common_names: [\"{prefix}");
    let at = text.get(..).and_then(|t| t.find(&needle)).ok_or_else(|| {
        Drift(format!(
            "no `{needle}…` subject in the router config: the ACL no longer pins a \
             {prefix}* common name, so substituting this rig's CN would silently miss and \
             the router would deny every key after a successful handshake"
        ))
    })?;
    let value_start = at + "cert_common_names: [\"".len();
    let rest = text.get(value_start..).unwrap_or_default();
    let value_len = rest
        .find('"')
        .ok_or_else(|| Drift(format!("unterminated {prefix}* common name")))?;
    let mut out = String::with_capacity(text.len() + cn.len());
    out.push_str(text.get(..value_start).unwrap_or_default());
    out.push_str(cn);
    out.push_str(rest.get(value_len..).unwrap_or_default());
    Ok(out)
}

/// The two rules the plant loop needs, as JSON5 objects.
fn plant_rules() -> String {
    format!(
        "\
      // Added by aluda's C6 rig (crates/aluda-hil/tests/support/router_config.rs).\n\
      // The shipped ACL lets a tool subscribe to telemetry but never publish, and the\n\
      // C6 plant loop has to publish the pose and the goal. Scoped to the plant's own\n\
      // keys; `@mw/node/**` is left exactly as the file has it.\n\
      {{ id: \"{ingress}\", permission: \"allow\", flows: [\"ingress\"],\n\
        messages: [\"put\", \"declare_subscriber\"], key_exprs: [\"{keys}\"] }},\n\
      {{ id: \"{egress}\", permission: \"allow\", flows: [\"egress\"],\n\
        messages: [\"put\", \"declare_subscriber\"], key_exprs: [\"{keys}\"] }},\n\
",
        ingress = RIG_RULES[0],
        egress = RIG_RULES[1],
        keys = PLANT_KEYS,
    )
}

/// `middleware`'s router config with this rig's CNs and plant rules.
///
/// `source` is the text of `deploy/zenoh/mtls/zenohd.json5`.
///
/// # Errors
///
/// [`Drift`] naming the anchor that is no longer in the file.
pub fn derive(source: &str, node_cn: &str, tool_cn: &str) -> Result<String, Drift> {
    // The shipped file must be what we think it is before anything is
    // substituted into it.
    for required in [
        "enable_mtls: true",
        "default_permission: \"deny\"",
        "/etc/mesh/tls/ca",
        "tls/0.0.0.0:7447",
    ] {
        if !source.contains(required) {
            return Err(Drift(format!(
                "the router config no longer contains {required:?}; the C6 rig's assumptions \
                 about middleware's own mesh router no longer hold"
            )));
        }
    }
    let mut out = substitute_cn(source, SUBJECT_PREFIXES[0], node_cn)?;
    out = substitute_cn(&out, SUBJECT_PREFIXES[1], tool_cn)?;

    let at = out.find(RULES_ANCHOR).ok_or_else(|| {
        Drift(format!(
            "no {RULES_ANCHOR:?} in the router config, so the plant loop's rules cannot be \
             added; without them the operator cannot publish and C6 would be denied"
        ))
    })? + RULES_ANCHOR.len();
    let mut with_rules = String::with_capacity(out.len() + 512);
    with_rules.push_str(out.get(..at).unwrap_or_default());
    with_rules.push_str(&plant_rules());
    with_rules.push_str(out.get(at..).unwrap_or_default());

    // Name the new rules in both policies.
    let mut text = with_rules;
    for anchor in POLICY_ANCHORS {
        if !text.contains(anchor) {
            return Err(Drift(format!(
                "no policy starting {anchor:?} in the router config, so the plant loop's \
                 rules cannot be granted to a subject; a rule no policy names has no effect"
            )));
        }
        let named = format!(
            "rules: [\"{}\", \"{}\", {}",
            RIG_RULES[0],
            RIG_RULES[1],
            anchor.trim_start_matches("rules: [")
        );
        text = text.replace(anchor, &named);
    }
    Ok(text)
}
