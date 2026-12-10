//! Behaviour tests for the structured Circom evaluator
//! (`codetracer_circom_recorder::evaluator`).
//!
//! Each test parses a small Circom program through the public entry point
//! (`parse_program_with_buses`), evaluates one template with
//! `evaluate_template`, and checks what the recorder would surface: the
//! output-signal values, and the step / variable / wire / component events
//! with their source lines. None of them needs the `circom` compiler.

use std::collections::HashMap;

use codetracer_circom_recorder::evaluator::{
    collect_boolean_signals, evaluate_template, parse_program_with_buses, AssignOp, Bus,
    EvalContext, EvalEvent, EvalEventKind, EvalResult, Function, Stmt, Template,
};

/// A parsed program, keyed the way `EvalContext` wants it.
struct Program {
    templates: HashMap<String, Template>,
    functions: HashMap<String, Function>,
    buses: HashMap<String, Bus>,
}

fn program(src: &str) -> Program {
    let (templates, functions, buses) = parse_program_with_buses(src);
    Program {
        templates: templates.into_iter().map(|t| (t.name.clone(), t)).collect(),
        functions: functions.into_iter().map(|f| (f.name.clone(), f)).collect(),
        buses: buses.into_iter().map(|b| (b.name.clone(), b)).collect(),
    }
}

fn template<'a>(p: &'a Program, name: &str) -> &'a Template {
    p.templates.get(name).unwrap_or_else(|| {
        panic!(
            "template `{name}` was not parsed; parsed: {:?}",
            p.templates.keys().collect::<Vec<_>>()
        )
    })
}

fn eval_with(p: &Program, name: &str, inputs: &[(&str, i64)], args: &[i64]) -> EvalResult {
    let ctx = EvalContext {
        templates: &p.templates,
        input_signals: inputs.iter().map(|(n, v)| (n.to_string(), *v)).collect(),
        generic_args: args.to_vec(),
        functions: &p.functions,
        buses: &p.buses,
    };
    evaluate_template(template(p, name), &ctx)
}

fn eval(src: &str, name: &str) -> EvalResult {
    eval_with(&program(src), name, &[], &[])
}

fn output(r: &EvalResult, name: &str) -> i64 {
    *r.outputs
        .get(name)
        .unwrap_or_else(|| panic!("no output `{name}`; outputs: {:?}", r.outputs))
}

/// `(line, name, value, is_bool)` of every variable event, in order.
fn variables(r: &EvalResult) -> Vec<(u32, String, i64, bool)> {
    r.events
        .iter()
        .filter_map(|e| match &e.kind {
            EvalEventKind::Variable {
                name,
                value,
                is_bool,
            } => Some((e.line, name.clone(), *value, *is_bool)),
            _ => None,
        })
        .collect()
}

fn variable(r: &EvalResult, name: &str) -> (u32, i64, bool) {
    variables(r)
        .into_iter()
        .rev()
        .find(|(_, n, _, _)| n == name)
        .map(|(l, _, v, b)| (l, v, b))
        .unwrap_or_else(|| panic!("no variable event for `{name}`; events: {:?}", r.events))
}

fn events_at(r: &EvalResult, line: u32) -> Vec<&EvalEvent> {
    r.events.iter().filter(|e| e.line == line).collect()
}

fn is_step(e: &EvalEvent) -> bool {
    matches!(e.kind, EvalEventKind::Step)
}

// ---------------------------------------------------------------------------
// Lexing and source lines
// ---------------------------------------------------------------------------

#[test]
fn events_carry_the_source_line_across_line_and_block_comments() {
    let src = "\
template T() {
  // a line comment
  /* a block comment
     spanning two lines */
  signal output x;
  x <== 1;
}
";
    let p = program(src);
    assert_eq!(template(&p, "T").line, 1);
    let r = eval_with(&p, "T", &[], &[]);
    assert_eq!(variable(&r, "x"), (6, 1, false));
    let decl = events_at(&r, 5);
    assert_eq!(decl.len(), 1, "one step at the `signal output x;` line");
    assert!(is_step(decl[0]));
}

#[test]
fn a_statement_split_over_lines_is_attributed_to_its_first_line() {
    let src = "\
template T() {
  signal output x;
  x
    <== 5;
}
";
    let r = eval(src, "T");
    assert_eq!(variable(&r, "x"), (3, 5, false));
}

// ---------------------------------------------------------------------------
// Operators
// ---------------------------------------------------------------------------

#[test]
fn arithmetic_logical_and_bitwise_operators_evaluate_like_circom() {
    let src = "\
template Ops() {
  signal output or_;
  signal output xor_;
  signal output le_;
  signal output gt_;
  signal output ge_;
  signal output ne_;
  signal output and_;
  signal output band;
  signal output shl;
  signal output shr;
  signal output modulo;
  signal output neg;
  signal output not0;
  signal output not7;
  signal output div0;
  signal output tern;
  or_ <== 1 || 0;
  xor_ <== 6 ^ 3;
  le_ <== 3 <= 3;
  gt_ <== 3 > 3;
  ge_ <== 4 >= 4;
  ne_ <== 3 != 4;
  and_ <== 1 && 0;
  band <== 6 & 3;
  shl <== 1 << 3;
  shr <== 16 >> 2;
  modulo <== 17 % 5;
  neg <== -(5) + 10;
  not0 <== !0;
  not7 <== !7;
  div0 <== 7 / 0;
  tern <== 5 ? 10 : 20;
}
";
    let r = eval(src, "Ops");
    let expected = [
        ("or_", 1),
        ("xor_", 5),
        ("le_", 1),
        ("gt_", 0),
        ("ge_", 1),
        ("ne_", 1),
        ("and_", 0),
        ("band", 2),
        ("shl", 8),
        ("shr", 4),
        ("modulo", 2),
        ("neg", 5),
        ("not0", 1),
        ("not7", 0),
        ("div0", 0),
        ("tern", 10),
    ];
    for (name, value) in expected {
        assert_eq!(output(&r, name), value, "output `{name}`");
    }
}

#[test]
fn signal_assign_without_constraint_is_parsed_and_evaluated() {
    let src = "\
template T() {
  signal output x;
  x <-- 7;
}
";
    let p = program(src);
    let ops: Vec<AssignOp> = template(&p, "T")
        .body
        .iter()
        .filter_map(|s| match s {
            Stmt::Assign { op, .. } => Some(op.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ops, vec![AssignOp::SignalAssign]);
    let r = eval_with(&p, "T", &[], &[]);
    assert_eq!(output(&r, "x"), 7);
}

#[test]
fn compound_and_increment_assignments_update_vars() {
    let src = "\
template T() {
  signal output inc;
  signal output sub;
  var a = 5;
  a++;
  inc <== a;
  var b = 5;
  b -= 2;
  sub <== b;
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "inc"), 6);
    assert_eq!(output(&r, "sub"), 3);
}

#[test]
fn for_loop_updates_decrement_and_multiply() {
    let src = "\
template T() {
  signal output down;
  signal output steps;
  var acc = 0;
  for (var i = 3; i > 0; i--) {
    acc += i;
  }
  down <== acc;
  var n = 0;
  for (var j = 1; j < 100; j *= 3) {
    n++;
  }
  steps <== n;
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "down"), 6);
    // j = 1, 3, 9, 27, 81
    assert_eq!(output(&r, "steps"), 5);
}

#[test]
fn for_loops_run_past_ten_iterations() {
    let src = "\
template T() {
  signal output total;
  var acc = 0;
  for (var i = 0; i < 20; i++) {
    acc += i;
  }
  total <== acc;
}
";
    assert_eq!(output(&eval(src, "T"), "total"), 190);
}

#[test]
fn a_for_loop_without_a_var_init_steps_once_per_iteration_on_its_header() {
    let src = "\
template T() {
  signal output total;
  var i;
  var acc = 0;
  for (i = 0; i < 2; i++) {
    acc += 5;
  }
  total <== acc;
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "total"), 10);
    let header = events_at(&r, 5);
    assert_eq!(
        header.len(),
        2,
        "one header event per iteration: {header:?}"
    );
    assert!(
        header.iter().all(|e| is_step(e)),
        "header events are plain steps: {header:?}"
    );
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

#[test]
fn input_and_output_signals_are_classified() {
    let src = "\
template T() {
  signal input a;
  signal input b;
  signal mid;
  signal output c;
  mid <== a + b;
  c <== mid * 2;
}
";
    let p = program(src);
    assert_eq!(
        template(&p, "T").input_signals,
        vec!["a".to_string(), "b".to_string()]
    );
    let r = eval_with(&p, "T", &[("a", 4), ("b", 5)], &[]);
    assert_eq!(output(&r, "c"), 18);
    assert!(
        !r.outputs.contains_key("mid"),
        "intermediate signals are not outputs"
    );
    // Inputs surface their value at their declaration line.
    assert_eq!(variable(&r, "a"), (2, 4, false));
    assert_eq!(variable(&r, "b"), (3, 5, false));
}

#[test]
fn an_input_that_is_not_supplied_reads_as_zero() {
    let src = "\
template T() {
  signal input a;
  signal output o;
  o <== a + 1;
}
";
    assert_eq!(output(&eval(src, "T"), "o"), 1);
}

#[test]
fn every_declared_output_is_reported_even_when_not_scalar() {
    let src = "\
template T() {
  signal output o[2];
  o[0] <== 4;
  o[1] <== 5;
}
";
    let r = eval(src, "T");
    assert_eq!(r.outputs.get("o"), Some(&0));
}

#[test]
fn tagged_signal_declarations_are_parsed() {
    let src = "\
template T() {
  signal input {binary} a;
  signal output {maxbit} y;
  y <== a + 1;
}
";
    let p = program(src);
    let r = eval_with(&p, "T", &[("a", 4)], &[]);
    assert_eq!(output(&r, "y"), 5);
}

#[test]
fn custom_and_parallel_template_modifiers_are_skipped() {
    let src = "\
template parallel P() {
  signal output o;
  o <== 3;
}
template custom C() {
  signal output o;
  o <== 4;
}
";
    let p = program(src);
    assert_eq!(output(&eval_with(&p, "P", &[], &[]), "o"), 3);
    assert_eq!(output(&eval_with(&p, "C", &[], &[]), "o"), 4);
}

#[test]
fn generic_parameters_bind_positionally_and_default_to_zero() {
    let src = "\
template G(A, B) {
  signal output o;
  o <== A * 10 + B;
}
";
    let p = program(src);
    assert_eq!(output(&eval_with(&p, "G", &[], &[3, 4]), "o"), 34);
    assert_eq!(output(&eval_with(&p, "G", &[], &[3]), "o"), 30);
}

#[test]
fn an_array_of_unknown_size_still_records_element_writes() {
    // `N` is not bound, so `s` starts empty; each write extends it.
    let src = "\
template T(N) {
  signal output o;
  signal s[N];
  for (var i = 0; i < 3; i++) {
    s[i] <== i + 1;
  }
  o <== s[0] + s[1] + s[2];
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "o"), 6);
    let names: Vec<String> = variables(&r)
        .into_iter()
        .map(|(_, n, _, _)| n)
        .filter(|n| n.starts_with("s["))
        .collect();
    assert_eq!(names, vec!["s[0]", "s[1]", "s[2]"]);
}

#[test]
fn array_reads_use_the_index() {
    let src = "\
template T() {
  signal output o;
  signal s[2];
  s[0] <== 1;
  s[1] <== 2;
  o <== s[1];
}
";
    assert_eq!(output(&eval(src, "T"), "o"), 2);
}

#[test]
fn an_index_that_cannot_be_resolved_is_named_with_a_placeholder() {
    let src = "\
template T() {
  signal s[2];
  s[k] <== 3;
}
";
    let r = eval(src, "T");
    assert_eq!(variable(&r, "s[?]"), (3, 3, false));
}

#[test]
fn var_declarations_and_assignments_are_not_boolean() {
    let src = "\
template T() {
  var v = 1;
  v = 0;
}
";
    let r = eval(src, "T");
    assert_eq!(
        variables(&r),
        vec![
            (2, "v".to_string(), 1, false),
            (3, "v".to_string(), 0, false)
        ]
    );
}

// ---------------------------------------------------------------------------
// Boolean-constrained signals
// ---------------------------------------------------------------------------

#[test]
fn boolean_constraint_patterns_are_recognised() {
    let src = "\
template T() {
  signal input b;
  signal input q;
  signal input r;
  signal input z;
  b * (b - 1) === 0;
  (r - 1) * r === 0;
  z * (z - 1) === 1;
  for (var i = 0; i < 2; i++) {
    q * (q - 1) === 0;
  }
}
";
    let p = program(src);
    let found = collect_boolean_signals(&template(&p, "T").body);
    let mut found: Vec<String> = found.into_iter().collect();
    found.sort();
    assert_eq!(found, vec!["b", "q", "r"]);
}

#[test]
fn a_boolean_input_is_flagged_at_its_declaration() {
    let src = "\
template T() {
  signal input s;
  s * (s - 1) === 0;
}
";
    let p = program(src);
    let r = eval_with(&p, "T", &[("s", 1)], &[]);
    assert_eq!(variable(&r, "s"), (2, 1, true));
}

#[test]
fn boolean_outputs_of_sub_components_stay_boolean_in_the_parent() {
    let src = "\
template Flag() {
  signal input flag;
  signal output out;
  flag * (flag - 1) === 0;
  out <== flag;
}
template Main() {
  signal output direct;
  signal output wrapped;
  component c = Flag();
  c.flag <== 1;
  direct <== c.flag;
  wrapped <== (c.flag);
}
";
    let r = eval(src, "Main");
    // The wire into the sub-component's Boolean input.
    assert_eq!(variable(&r, "c.flag"), (11, 1, true));
    // Reads of the Boolean signal back in the parent, bare and parenthesised.
    assert_eq!(variable(&r, "direct"), (12, 1, true));
    assert_eq!(variable(&r, "wrapped"), (13, 1, true));
}

// ---------------------------------------------------------------------------
// Sub-components
// ---------------------------------------------------------------------------

const DOUBLE: &str = "\
template Double() {
  signal input x;
  signal output y;
  y <== x * 2;
}
";

#[test]
fn a_component_without_inputs_feeds_a_later_wire() {
    let src = format!(
        "{DOUBLE}\
template Nine() {{
  signal output o;
  o <== 9;
}}
template Main() {{
  signal output r;
  component k = Nine();
  component d = Double();
  d.x <== k.o;
  r <== d.y;
}}
"
    );
    assert_eq!(output(&eval(&src, "Main"), "r"), 18);
}

#[test]
fn wires_and_component_entries_are_reported() {
    let src = format!(
        "{DOUBLE}\
template G(A, B) {{
  signal output o;
  o <== A + B;
}}
template Main() {{
  signal output r;
  component g = G(3, 4);
  component d = Double();
  d.x <== 5;
  r <== d.y + g.o;
}}
"
    );
    let r = eval(&src, "Main");
    assert_eq!(output(&r, "r"), 17);
    let enters: Vec<(String, String, Vec<i64>)> = r
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EvalEventKind::ComponentEnter {
                comp_name,
                template,
                args,
            } => Some((comp_name.clone(), template.clone(), args.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        enters,
        vec![
            ("g".to_string(), "G".to_string(), vec![3, 4]),
            ("d".to_string(), "Double".to_string(), vec![]),
        ]
    );
    let wires: Vec<(String, String, i64)> = r
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EvalEventKind::Wire {
                comp_name,
                signal_name,
                value,
            } => Some((comp_name.clone(), signal_name.clone(), *value)),
            _ => None,
        })
        .collect();
    assert_eq!(wires, vec![("d".to_string(), "x".to_string(), 5)]);
}

#[test]
fn only_the_taken_branch_wires_a_component() {
    let src = format!(
        "{DOUBLE}\
template Main() {{
  signal output r;
  var mode = 1;
  component d = Double();
  if (mode == 1) {{
    d.x <== 5;
  }} else {{
    d.x <== 50;
  }}
  r <== d.y;
}}
"
    );
    assert_eq!(output(&eval(&src, "Main"), "r"), 10);
}

#[test]
fn component_arrays_are_instantiated_and_wired_per_element() {
    let src = format!(
        "{DOUBLE}\
template Main() {{
  signal output total;
  component s[3];
  for (var i = 0; i < 3; i++) {{
    s[i] = Double();
    s[i].x <== 5;
  }}
  total <== s[0].y + s[1].y + s[2].y;
}}
"
    );
    let r = eval(&src, "Main");
    // Every element is evaluated with its own wire: 3 * (5 * 2).
    assert_eq!(output(&r, "total"), 30);

    let enters: Vec<String> = r
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EvalEventKind::ComponentEnter { comp_name, .. } => Some(comp_name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(enters, vec!["s[0]", "s[1]", "s[2]"]);

    let wires: Vec<(String, String, i64)> = r
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EvalEventKind::Wire {
                comp_name,
                signal_name,
                value,
            } => Some((comp_name.clone(), signal_name.clone(), *value)),
            _ => None,
        })
        .collect();
    assert_eq!(
        wires,
        vec![
            ("s[0]".to_string(), "x".to_string(), 5),
            ("s[1]".to_string(), "x".to_string(), 5),
            ("s[2]".to_string(), "x".to_string(), 5),
        ]
    );

    // The `component s[3];` declaration line is a single plain step.
    let decl = events_at(&r, 8);
    assert_eq!(decl.len(), 1, "{decl:?}");
    assert!(is_step(decl[0]));
}

// ---------------------------------------------------------------------------
// Buses
// ---------------------------------------------------------------------------

#[test]
fn bus_inputs_expose_their_fields_defaulting_to_zero() {
    let src = "\
bus Point() {
  signal x;
  signal y;
}
template T() {
  input Point() p;
  signal output o;
  o <== p.x + p.y + 5;
}
";
    let p = program(src);
    assert_eq!(
        p.buses.get("Point").map(|b| b.fields.clone()),
        Some(vec!["x".to_string(), "y".to_string()])
    );
    assert_eq!(
        template(&p, "T").input_buses,
        vec![("p".to_string(), "Point".to_string())]
    );
    assert_eq!(output(&eval_with(&p, "T", &[], &[]), "o"), 5);
}

// ---------------------------------------------------------------------------
// Functions
// ---------------------------------------------------------------------------

#[test]
fn functions_are_called_from_signal_assignments() {
    let src = "\
function noReturn(x) {
  var y = x;
}
function defaultVar() {
  var x;
  return x + 2;
}
function pick(c) {
  if (c == 1) {
    return 10;
  } else {
    return 20;
  }
}
function firstSquareAbove(n) {
  for (var i = 0; i < 100; i++) {
    if (i * i > n) {
      return i;
    }
  }
  return 99;
}
function sumBelow(n) {
  var acc = 0;
  for (var i = 0; i < n; i++) {
    acc += i;
  }
  return acc;
}
template T() {
  signal output a;
  signal output b;
  signal output c1;
  signal output c2;
  signal output d;
  signal output e;
  a <== noReturn(3) + 1;
  b <== defaultVar();
  c1 <== pick(1);
  c2 <== pick(2);
  d <== firstSquareAbove(10);
  e <== sumBelow(20);
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "a"), 1, "a function without `return` yields 0");
    assert_eq!(output(&r, "b"), 2);
    assert_eq!(output(&r, "c1"), 10);
    assert_eq!(output(&r, "c2"), 20);
    assert_eq!(output(&r, "d"), 4);
    assert_eq!(output(&r, "e"), 190);
}

/// Circom: "The execution of the return statement returns the control to the
/// caller of the function." That holds for `return 0;` too, in either branch of
/// an `if`; a taken branch without a `return` falls through to what follows.
#[test]
fn a_return_0_inside_an_if_returns_0_from_the_function() {
    let src = "\
function f(x) {
    if (x == 0) {
        return 0;
    }
    return 7;
}
function g(x) {
    var y = 0;
    if (x != 0) {
        y = 1;
    } else {
        return 0;
    }
    return 7 + y;
}
template T() {
    signal output f0;
    signal output f1;
    signal output g0;
    signal output g1;
    f0 <== f(0);
    f1 <== f(1);
    g0 <== g(0);
    g1 <== g(1);
}
";
    let r = eval(src, "T");
    assert_eq!(output(&r, "f0"), 0, "f(0) returns from the then-branch");
    assert_eq!(output(&r, "f1"), 7, "f(1) skips the if");
    assert_eq!(output(&r, "g0"), 0, "g(0) returns from the else-branch");
    assert_eq!(output(&r, "g1"), 8, "g(1) falls through its then-branch");
}
