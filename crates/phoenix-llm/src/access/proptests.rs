//! Property tests for access-plan request-name translation.

use super::*;
use crate::{all_models, EffortCapabilities};
use proptest::prelude::*;

fn arb_spec() -> impl Strategy<Value = ModelSpec> {
    let specs: Vec<ModelSpec> = all_models()
        .into_iter()
        .filter(|spec| spec.backend != ModelBackend::Mock)
        .collect();
    (
        proptest::sample::select(specs),
        "([a-z]{1,6}/){0,2}[a-z0-9.-]{1,12}",
    )
        .prop_map(|(mut spec, request)| {
            spec.default_request_name = RequestModelName::from(request);
            spec
        })
}

fn arb_prefix() -> impl Strategy<Value = String> {
    "[a-z]{1,6}/"
}

fn all_protocols(prefix: &str) -> PrefixRule {
    PrefixRule(
        Protocol::ALL
            .into_iter()
            .map(|protocol| (protocol, prefix.to_owned()))
            .collect(),
    )
}

fn rules(strip: Option<&str>, add: Option<&str>, overrides: BTreeMap<String, String>) -> NameRules {
    NameRules::new(
        strip.map(all_protocols).unwrap_or_default(),
        add.map(all_protocols).unwrap_or_default(),
        overrides,
    )
}

fn snapshot(spec: &ModelSpec) -> (String, String, EffortCapabilities, usize, u32) {
    (
        spec.id.clone(),
        spec.default_request_name.as_str().to_owned(),
        spec.effort_capabilities.clone(),
        spec.context_window,
        spec.output_token_limit(),
    )
}

proptest! {
    #[test]
    fn add_prefix_is_idempotent(spec in arb_spec(), add in arb_prefix()) {
        let rules = rules(None, Some(&add), BTreeMap::new());
        let once = rules.request_name(&spec, false);
        prop_assert!(once.as_str().starts_with(&add));
        let mut again = spec.clone();
        again.default_request_name = once.clone();
        prop_assert_eq!(rules.request_name(&again, false), once);
    }

    #[test]
    fn strip_then_add(
        mut spec in arb_spec(),
        strip in arb_prefix(),
        add in arb_prefix(),
        carries_strip in any::<bool>(),
    ) {
        if carries_strip {
            spec.default_request_name =
                RequestModelName::from(format!("{strip}{}", spec.default_request_name.as_str()));
        }
        let base = spec.default_request_name.as_str();
        let stripped = base.strip_prefix(strip.as_str()).unwrap_or(base);
        let expected = if stripped.starts_with(&add) {
            stripped.to_owned()
        } else {
            format!("{add}{stripped}")
        };
        let name = rules(Some(&strip), Some(&add), BTreeMap::new()).request_name(&spec, false);
        prop_assert_eq!(name.as_str(), expected.as_str());
        let strip_only = rules(Some(&strip), None, BTreeMap::new()).request_name(&spec, false);
        prop_assert_eq!(strip_only.as_str(), stripped);
    }

    #[test]
    fn override_beats_prefix_rules(
        spec in arb_spec(),
        strip in arb_prefix(),
        add in arb_prefix(),
        exact in "[A-Za-z0-9/._-]{1,20}",
    ) {
        let overrides = BTreeMap::from([(spec.id.clone(), exact.clone())]);
        let name = rules(Some(&strip), Some(&add), overrides).request_name(&spec, false);
        prop_assert_eq!(name.as_str(), exact.as_str());
    }

    #[test]
    fn codex_oauth_ignores_every_rule(
        spec in arb_spec(),
        strip in arb_prefix(),
        add in arb_prefix(),
        exact in "[a-z]{1,8}",
    ) {
        let overrides = BTreeMap::from([(spec.id.clone(), exact)]);
        let name = rules(Some(&strip), Some(&add), overrides).request_name(&spec, true);
        prop_assert_eq!(name, spec.default_request_name.clone());
    }

    #[test]
    fn translation_never_changes_catalog_identity_or_capabilities(
        spec in arb_spec(),
        strip in proptest::option::of(arb_prefix()),
        add in proptest::option::of(arb_prefix()),
        codex in any::<bool>(),
    ) {
        let before = snapshot(&spec);
        let _ = rules(strip.as_deref(), add.as_deref(), BTreeMap::new()).request_name(&spec, codex);
        prop_assert_eq!(snapshot(&spec), before);
    }
}
