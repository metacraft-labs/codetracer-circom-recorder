//! Behaviour tests for the signal-path helpers
//! (`codetracer_circom_recorder::signal_hierarchy`).
//!
//! They complement the unit tests next to the module with the edge cases a
//! `.sym`-file reader meets: bare names, paths that leave out the `main`
//! root, unsorted array elements, several sibling components.

use codetracer_circom_recorder::signal_hierarchy::{build_hierarchy, PathComponent, SignalPath};

fn signals(pairs: &[(&str, i64)]) -> Vec<(String, i64)> {
    pairs.iter().map(|(n, v)| (n.to_string(), *v)).collect()
}

fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort();
    v
}

// ---------------------------------------------------------------------------
// SignalPath
// ---------------------------------------------------------------------------

#[test]
fn an_indexed_path_component_displays_with_brackets() {
    let c = PathComponent {
        name: "values".to_string(),
        index: Some(2),
    };
    assert_eq!(c.to_string(), "values[2]");
    assert_eq!(
        SignalPath::parse("main.comp.values[2]").full_name(),
        "main.comp.values[2]"
    );
}

#[test]
fn an_empty_path_has_no_leaf_and_no_parent() {
    let empty = SignalPath { components: vec![] };
    assert_eq!(empty.leaf_name(), "");
    assert_eq!(empty.leaf_index(), None);
    assert_eq!(empty.parent(), None);
    assert!(empty.component_path().is_empty());
}

#[test]
fn a_single_component_path_has_no_parent() {
    assert_eq!(SignalPath::parse("main").parent(), None);
}

#[test]
fn a_component_path_is_empty_for_short_paths() {
    assert!(SignalPath::parse("out").component_path().is_empty());
    assert!(SignalPath::parse("main.out").component_path().is_empty());
}

#[test]
fn an_index_is_parsed_only_when_it_is_a_number() {
    let p = SignalPath::parse("main.values[12]");
    assert_eq!(p.leaf_name(), "values");
    assert_eq!(p.leaf_index(), Some(12));
    let q = SignalPath::parse("main.values[i]");
    assert_eq!(q.leaf_name(), "values");
    assert_eq!(q.leaf_index(), None);
}

// ---------------------------------------------------------------------------
// SignalHierarchy
// ---------------------------------------------------------------------------

#[test]
fn component_queries_accept_paths_with_or_without_the_main_root() {
    let h = build_hierarchy(&signals(&[
        ("main.in", 1),
        ("main.adder.a", 2),
        ("main.adder.inner.z", 3),
    ]));
    assert_eq!(
        h.get_signals_for_component(&["main", "adder"]),
        vec![("a".to_string(), 2)]
    );
    assert_eq!(
        h.get_signals_for_component(&["adder"]),
        vec![("a".to_string(), 2)]
    );
    assert_eq!(
        h.get_signals_for_component(&["adder", "inner"]),
        vec![("z".to_string(), 3)]
    );
    assert_eq!(
        h.get_child_components(&["adder"]),
        vec!["inner".to_string()]
    );
    assert_eq!(
        h.get_child_components(&["main", "adder"]),
        vec!["inner".to_string()]
    );
    // A path whose first segment names no component finds nothing, rather
    // than falling back to the root.
    assert!(h.get_signals_for_component(&["other"]).is_empty());
    assert!(h.get_child_components(&["other"]).is_empty());
}

#[test]
fn array_signals_are_filtered_by_base_name_and_sorted_by_index() {
    let h = build_hierarchy(&signals(&[
        ("main.values[2]", 300),
        ("main.other[0]", 9),
        ("main.values[0]", 100),
        ("main.values[1]", 200),
        ("main.values", 7),
    ]));
    assert_eq!(
        h.get_array_signals(&["main"], "values"),
        vec![(0, 100), (1, 200), (2, 300)]
    );
    assert_eq!(h.get_array_signals(&["main"], "other"), vec![(0, 9)]);
}

#[test]
fn flatten_restores_full_names_across_sibling_components() {
    let input = signals(&[
        ("main.a", 1),
        ("main.left.x", 2),
        ("main.left.deep.y", 3),
        ("main.right.x", 4),
        ("main.v[1]", 5),
    ]);
    let h = build_hierarchy(&input);
    assert_eq!(sorted(h.flatten()), sorted(input));
}

#[test]
fn signals_without_the_main_root_hang_off_the_root() {
    let h = build_hierarchy(&signals(&[("adder.out", 5), ("top", 6)]));
    assert_eq!(
        h.get_signals_for_component(&["main"]),
        vec![("top".to_string(), 6)]
    );
    assert_eq!(
        h.get_signals_for_component(&["main", "adder"]),
        vec![("out".to_string(), 5)]
    );
}

#[test]
fn a_bare_root_name_is_not_a_signal() {
    let h = build_hierarchy(&signals(&[("main", 1), ("main.a", 2)]));
    assert_eq!(h.flatten(), vec![("main.a".to_string(), 2)]);
}
