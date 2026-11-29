//! Narrowing by initialization and assignment, and the types of unannotated
//! global `var` bindings. Negative cases assert that no write, call, or control
//! flow edge leaves a false non-`nil` fact behind.
use cog::{bytecode, frontend, interpreter, project};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const PRELUDE: &str = r#"@!include("std") use io; use iter; use eq; use err::Error;
struct Node { value: int, next: Node? }
enum State { Idle, Busy(job: int) }
fn load() -> int { 7 }
fn maybe() -> int? { nil }
fn need(value: int) -> int { value }
fn node() -> Node { Node(value: 3, next: nil) }
fn touch() {}
fn flag() -> bool { false }
fn fails() -> int { [1][3] as int }
"#;

fn source(body: &str) -> String {
    format!("{PRELUDE}\n{body}")
}

fn execute(program: &cog::backend::CompiledProgram) -> String {
    let program = bytecode::decode(&bytecode::encode(program).unwrap()).unwrap();
    let mut output = Vec::new();
    interpreter::run_with(&program, &mut output).unwrap_or_else(|error| panic!("{error}"));
    String::from_utf8(output).unwrap()
}

fn run(body: &str) -> String {
    let compiled = project::compile_source("narrowing.cog", &source(body))
        .unwrap_or_else(|error| panic!("{body}\n{error}"));
    execute(&compiled)
}

fn error(body: &str) -> String {
    let source = source(&format!("{body}\nfn main() {{}}"));
    match project::compile_source("narrowing.cog", &source) {
        Ok(_) => panic!("accepted: {body}"),
        Err(error) => error,
    }
}

/// Every body must fail because a value may be `nil` where `int` is required.
#[track_caller]
fn rejects_nil(bodies: &[&str]) {
    for body in bodies {
        let error = error(body);
        // Only a type error may reject the body: any other error would hide a
        // proof that survived. The mutability pass adds E1006 to a body whose
        // types are already rejected.
        let codes: Vec<&str> = error
            .lines()
            .filter_map(|line| line.strip_prefix("error[")?.split(']').next())
            .collect();
        assert!(
            codes.iter().any(|code| *code != "E1006")
                && codes
                    .iter()
                    .all(|code| matches!(*code, "E2001" | "E2002" | "E2004" | "E1006"))
                && (error.contains("int?") || error.contains("may be `nil`")),
            "{body}\n{error}"
        );
    }
}

#[track_caller]
fn rejects(body: &str, expected: &str) {
    let error = error(body);
    assert!(error.contains(expected), "{body}\n{error}");
}

#[test]
fn an_assignment_in_a_nil_branch_narrows_the_successor() {
    assert_eq!(
        run(r#"
        fn cached(start: int?) -> int {
            var value = start;
            if value == nil { value = load(); }
            value
        }
        fn main() {
            var x: int? = nil;
            if x == nil { x = load(); }
            io::println(need(x))!!;
            io::println(cached(nil))!!;
            io::println(cached(2))!!;
        }
        "#),
        "7\n7\n2\n"
    );
}

#[test]
fn a_non_nil_initializer_or_assignment_narrows_every_kind_of_type() {
    assert_eq!(
        run(r#"
        fn twice(value: int) -> int { value * 2 }
        fn main() {
            var a: int? = 5;
            a += 1;
            a = a + 1;
            const b: int? = 2;
            const n: Node? = node();
            var s: State? = State::Idle();
            s = State::Busy(4);
            const items: int[]? = [1, 2];
            var empty: int[]? = [];
            var holes: int?[]? = [3];
            const pair: (int, int)? = (1, 2);
            const f: (fn(int) -> int)? = twice;
            var text: str? = nil;
            text = $"{a}";
            io::println(need(a) + need(b))!!;
            io::println(n.value + items[1] + pair.0 + (f)(4))!!;
            empty.append(1);
            holes.append(nil);
            io::println(empty.len() + holes.len() + text.len())!!;
            match s {
                State::Idle => io::println("idle")!!,
                State::Busy(job) => io::println(job)!!,
            }
        }
        "#),
        "9\n14\n4\n4\n"
    );
}

#[test]
fn the_narrowed_type_drives_inference_unless_a_destination_declares_nil() {
    assert_eq!(
        run(r#"
        struct Box[T: type] { value: T }
        fn same[T: type](value: T) -> T { value }
        fn main() {
            var x: int? = nil;
            x = 4;
            const boxed = Box(value: x);
            const nullable: Box[int?] = Box(value: x);
            const items = [same(x)];
            var assigned: int[]? = nil;
            assigned = [];
            assigned.append(items[0]);
            io::println(need(boxed.value) + need(assigned[0]))!!;
            io::println(nullable.value)!!;
        }
        "#),
        "8\n4\n"
    );
    for (body, expected) in [
        (
            "fn f() { var x: int? = 4; var items = [x]; items.append(nil); }",
            "nil",
        ),
        (
            "fn f() { const head: Node? = node(); var current = head; current = current.next; }",
            "Node?",
        ),
    ] {
        rejects(body, expected);
    }
}

#[test]
fn an_empty_array_assigned_over_nil_takes_the_declared_element_type() {
    assert_eq!(
        run(r#"
        var shared: int[]? = nil;
        fn main() {
            var local: int[]? = nil;
            if local == nil { local = []; }
            local.append(1);
            shared = [];
            shared.append(2);
            var holes: int?[]? = nil;
            holes = [];
            holes.append(nil);
            var captured: int[]? = nil;
            const reset = fn[var captured]() -> nil { captured = []; };
            (reset)();
            if captured == nil { crash("not reset"); }
            captured.append(3);
            if shared == nil || captured == nil { crash("cleared"); }
            io::println(local[0] + shared[0] + captured[0] + holes.len())!!;
        }
        "#),
        "7\n"
    );
}

#[test]
fn a_crash_fallback_narrows_the_written_binding() {
    assert_eq!(
        run(r#"
        fn find(found: bool) -> int? { if found { 3 } else { nil } }
        fn main() {
            var x: int? = nil;
            x = find(true) ?? crash("missing");
            const y: int? = find(true) ?? crash("missing");
            var z: int? = nil;
            if z == nil { z = find(true); }
            if z == nil { crash("still missing"); }
            io::println(need(x) + need(y) + need(z))!!;
        }
        "#),
        "9\n"
    );
}

#[test]
fn assignments_on_every_path_narrow_the_join() {
    assert_eq!(
        run(r#"
        fn pick(choose: int) -> int {
            var x: int? = nil;
            if choose == 0 { x = 1; } else if choose == 1 { x = 2; } else { return 0; }
            var y: int? = nil;
            const state = State::Busy(choose);
            when state is Error { return 0; }
            match state {
                State::Idle => { y = 10; },
                State::Busy(job) => { y = job; },
            }
            var v: int? = nil;
            match State::Busy(choose) {
                State::Idle => { v = 10; },
                _ => { v = 0; },
            }
            if v == nil { return 0; }
            var z: int? = nil;
            try { z = load(); } catch(failure) { return 0; }
            var w: int? = nil;
            while true { w = 100; break; }
            x + y + z + w
        }
        fn main() { io::println(pick(1))!!; io::println(pick(2))!!; }
        "#),
        "110\n0\n"
    );
}

#[test]
fn nil_nullable_and_unproven_writes_do_not_narrow() {
    rejects_nil(&[
        "fn f() -> int { const x: int? = nil; x }",
        "fn f() -> int { const x: int? = maybe(); x }",
        "fn f() -> int { var x: int? = 5; x = nil; x }",
        "fn f() -> int { var x: int? = 5; x = maybe(); x }",
        "fn f(y: int?) -> int { var x: int? = 5; x = y; x }",
        "fn f(c: bool) -> int { var x: int? = 5; if c { x = nil; } x }",
        "fn f(c: bool) -> int { var x: int? = 5; x = if c { 1 } else { nil }; x }",
        "fn f() -> int { const (a, b): (int?, int) = (1, 2); a }",
        "fn f(x: int?) -> int { const y: int? = x; y }",
        "fn f() -> int { var x: Node? = node(); x = x.next; x.value }",
    ]);
    // An Error binding is not a proof about the normal value.
    rejects_nil(&[
        "fn f() -> int { var x: int? = nil; try { fails(); } catch(e) { x = e; return need(x); } 0 }",
    ]);
}

#[test]
fn a_dynamic_write_does_not_narrow() {
    rejects(
        "fn f(d) -> int { var x = maybe(); x = 5; x = d; need(x) }",
        "dynamic",
    );
    rejects(
        "fn f(d) -> int { var x = maybe(); x = d; x = 5; need(x) }",
        "dynamic",
    );
}

#[test]
fn a_write_on_one_branch_does_not_narrow_the_join() {
    rejects_nil(&[
        "fn f(c: bool) -> int { var x: int? = nil; if c { x = 5; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; if c {} else { x = 5; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; const y = if c { x = 5; 1 } else { 2 }; x }",
        "fn f(c: bool) -> int { var x: int? = nil; c && (match 0 { _ => { x = 5; true } }); x }",
        "fn f(c: bool) -> int { var x: int? = nil; c || (match 0 { _ => { x = 5; true } }); x }",
        "fn f(c: bool) -> int { var x: int? = nil; if c && (match 0 { _ => { x = 5; true } }) { return x; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; if c || (match 0 { _ => { x = 5; false } }) { return x; } 0 }",
        "fn f(y: int?) -> int { var x: int? = nil; y ?? (match 0 { _ => { x = 5; 0 } }); x }",
        "fn f() -> int { var x: int? = nil; fails() ?! (match 0 { _ => { x = 5; 0 } }); x }",
        "fn f(s: State) -> int { var x: int? = nil; match s { State::Idle => { x = 5; }, _ => {} } x }",
        "fn f(s: State) -> int { var x: int? = nil; match s { State::Idle => { x = 5; }, State::Busy(j) => {} } x }",
    ]);
}

const BROKEN: &str = "fn broken() -> bool { [true][3] } fn lost() -> State { [State::Idle()][3] }";

/// Assigns `x` in every arm of a `match` whose value is used.
const VALUE_MATCH: &str =
    "const y = match s { State::Idle => { x = 1; 1 }, State::Busy(j) => { x = j; j } };";

#[test]
fn an_error_that_skips_every_branch_leaves_no_proof() {
    // Each of these paths really continues with `nil`.
    assert_eq!(
        run(&format!(
            r#"{BROKEN}
            fn show(x: int?) {{ io::println(x ?? -1)!!; }}
            fn main() {{
                const s = lost();
                var a: int? = nil;
                {VALUE_MATCH}
                show(a);
                var b: int? = nil;
                const skipped = match 0 {{ _ if broken() => {{ b = 1; }}, _ => {{ b = 2; }} }};
                show(b);
                var c: int? = nil;
                const unused = if broken() {{ c = 1; 1 }} else {{ c = 2; 2 }};
                show(c);
                var d: int? = nil;
                const tail = when 0 is int {{ if broken() {{ d = 1; 1 }} else {{ d = 2; 2 }} }};
                show(d);
            }}
            "#
        )
        .replace("x = ", "a = ")),
        "-1\n-1\n-1\n-1\n"
    );
    for body in [
        format!("fn f(s: State) -> int {{ var x: int? = nil; {VALUE_MATCH} x }}"),
        "fn f() -> int { var x: int? = nil;
            const y = match 0 { _ if broken() => { x = 1; }, _ => { x = 2; } }; x }"
            .into(),
        "fn f(c: bool) -> int { var x: int? = nil;
            const y = if c { x = 1; 1 } else { x = 2; 2 }; x }"
            .into(),
        "fn f(c: bool) -> int { var x: int? = nil;
            const y = if c || broken() { x = 1; 1 } else { x = 2; 2 }; x }"
            .into(),
        "fn f(c: bool) -> int { var x: int? = nil;
            const y = when 0 is int { if c { x = 1; 1 } else { x = 2; 2 } } else { x = 3; 3 }; x }"
            .into(),
        "fn f(c: bool) -> int { var x: int? = nil;
            const y = match 0 { _ => if c { x = 1; 1 } else { x = 2; 2 } }; x }"
            .into(),
        "fn f(x: int?) -> int { const y = if x == nil || broken() { return 0; } else { 1 }; x }"
            .into(),
        // Only a test that an Error passes rules the Error scrutinee out.
        format!(
            "fn f(s: State) -> int {{ var x: int? = nil;
                match s {{ Node => {{}}, _ => {{}} }} {VALUE_MATCH} x }}"
        ),
        format!(
            "fn f(from: State) -> int {{ var s: State = from; var x: int? = nil;
                when s is Error {{ return 0; }} s = lost(); {VALUE_MATCH} x }}"
        ),
        format!(
            "fn f(from: State) {{ var s: State = from; when s is Error {{ return; }}
                defer {{ var x: int? = nil; {VALUE_MATCH} need(x); }}
                s = lost(); }}"
        ),
        // Destructuring an Error continues, so the later write is reachable.
        "fn f() -> int { var x: int? = 5; try { fails(); } catch(e) {
            const (a, b) = e; const c = a; x = nil; return need(x); } 0 }"
            .into(),
    ] {
        rejects_nil(&[&format!("{BROKEN} {body}")]);
    }
    // An Error operand of a nil comparison is not nil, and a scrutinee proven
    // not to be an Error always runs an arm.
    assert_eq!(
        run(&format!(
            r#"
        fn compared(x: int?) -> int {{
            const one = if x == nil {{ return 0; }} else {{ 1 }};
            need(x) + one
        }}
        fn guarded(x: int?) -> int {{
            const one = match 0 {{ _ if x == nil => {{ return 0; }}, _ => 1 }};
            need(x) + one
        }}
        fn matched(s: State) -> int {{
            var x: int? = nil;
            when s is Error {{ return 0; }}
            {VALUE_MATCH}
            x
        }}
        fn main() {{
            io::println(compared(2) + guarded(3) + matched(State::Busy(4)))!!;
        }}
        "#
        )),
        "11\n"
    );
}

#[test]
fn assignments_in_every_arm_of_a_match_statement_prove_the_variable() {
    // An Error scrutinee or condition leaves the function, so what follows
    // runs only after an arm.
    assert_eq!(
        run(&format!(
            r#"{BROKEN}
            fn pick(s: State) -> int {{
                var x: int? = nil;
                match s {{ State::Idle => {{ x = 1; }}, State::Busy(j) => {{ x = j; }} }}
                io::println("matched")!!;
                need(x)
            }}
            fn nested(s: State, c: bool) -> int {{
                var x: int? = nil;
                match s {{
                    State::Idle => match s {{ State::Idle => {{ x = 1; }}, State::Busy(j) => {{ x = j; }} }},
                    State::Busy(j) => if c {{ x = j; }} else {{ x = 0; }},
                }}
                need(x)
            }}
            fn in_arm(c: bool) -> int {{
                var x: int? = nil;
                match 0 {{ _ => if c {{ x = 1; }} else {{ x = 2; }} }}
                need(x)
            }}
            fn report(value: int) {{ io::println(value)!!; }}
            fn main() {{
                report(pick(State::Busy(5)));
                report(nested(State::Busy(6), true) + nested(State::Idle(), true));
                report(in_arm(true));
                const missing = pick(lost());
                when missing is Error {{ io::println("pick failed")!!; }}
                const skipped = nested(State::Busy(1), broken());
                when skipped is Error {{ io::println("nested failed")!!; }}
                const arm = in_arm(broken());
                when arm is Error {{ io::println("arm failed")!!; }}
            }}
            "#
        )),
        "matched\n5\n7\n1\npick failed\nnested failed\narm failed\n"
    );
}

#[test]
fn an_error_that_passes_diverging_branches_is_not_unreachable() {
    // Every branch returns, but an Error runs none of them and continues.
    for body in [
        "const ignored = if broken() { return 0; } else { return 0; };",
        "const ignored = match lost() { State::Idle => { return 0; }, State::Busy(j) => { return j; } };",
        "const ignored = match 0 { _ if broken() => { return 0; }, _ => { return 0; } };",
        "const ignored = match 0 { _ => if broken() { return 0; } else { return 0; } };",
        "const ignored = false && (match 0 { _ => { return 0; } });",
        "const ignored = true || (match 0 { _ => { return 0; } });",
        "const ignored = nothing() ?? (match 0 { _ => { return 0; } });",
        "try { const f = fn() -> int { var y: int? = nil;
            if flag() { const i = if broken() { return 0; } else { return 0; }; } else { y = 1; }
            y }; (f)(); } catch(failure) {}",
    ] {
        rejects_nil(&[&format!(
            "{BROKEN} fn nothing() -> nil {{ [nil][3] }}
            fn f(c: bool) -> int {{ var x: int? = nil;
                if c {{ {body} }} else {{ x = 1; }}
                x }}"
        )]);
    }
}

#[test]
fn a_closure_does_not_inherit_its_creation_sites_error_handler() {
    for wrapper in ["try { CLOSURE } catch(failure) {}", "defer { CLOSURE }"] {
        let closure = "const compute = fn[](c: bool) -> int { var x: int? = nil;
            if c { const ignored = if broken() { return 0; } else { return 0; }; }
            else { x = 1; } x };";
        rejects_nil(&[&format!(
            "{BROKEN} fn f() {{ {} }}",
            wrapper.replace("CLOSURE", closure),
        )]);
    }
    // A closure created in a `defer` block still returns from itself.
    assert_eq!(
        run(r#"
        fn main() {
            defer {
                const double = fn[](value: int) -> int { return value * 2; };
                io::println((double)(21))!!;
            }
        }
        "#),
        "42\n"
    );
}

#[test]
fn a_skipped_right_operand_that_returns_leaves_the_left_path() {
    assert_eq!(
        run(r#"
        fn and(c: bool) -> int {
            const ignored = c && (match 0 { _ => { return 1; } });
            2
        }
        fn or(c: bool) -> int {
            const ignored = c || (match 0 { _ => { return 3; } });
            4
        }
        fn proven(x: int?) -> int {
            const ignored = x != nil || (match 0 { _ => { return 0; } });
            need(x)
        }
        fn statement(x: int?) -> int {
            if x == nil && (match 0 { _ => { return 0; } }) {}
            need(x)
        }
        fn main() {
            io::println($"{and(true)} {and(false)} {or(true)} {or(false)}")!!;
            io::println(proven(5) + proven(nil) + statement(6) + statement(nil))!!;
        }
        "#),
        "1 2 4 3\n11\n"
    );
    rejects_nil(&["fn f(c: bool) -> int { var x: int? = nil;
            if c { const ignored = c && (match 0 { _ => { return 0; } }); } else { x = 1; } x }"]);
}

#[test]
fn a_global_written_before_its_initializer_is_checked_is_still_constrained() {
    for body in [
        "const clear = fn[]() -> nil { g = dynamic(); }; var g = 1; fn dynamic() { nil }
            fn read() -> int { clear; g }",
        "const clear = fn[]() -> nil { g += dynamic(); }; var g = 1; fn dynamic() { 1 }
            fn read() -> int { g }",
        "const first = match 0 { _ => { const set = fn[]() -> nil { g = dynamic(); }; set } };
            var g = 1; fn dynamic() { nil } fn read() -> int { g }",
    ] {
        rejects(body, "dynamic");
    }
    for (body, expected) in [
        (
            "const set = fn[]() -> nil { g = \"text\"; }; var g = 1;",
            "declared as int",
        ),
        (
            "const set = fn[]() -> nil { g = nil; }; var g = 1;",
            "declared as int",
        ),
        ("const set = fn[]() -> nil { g = 1; }; var g = nil;", "nil"),
    ] {
        rejects(body, expected);
    }
    assert_eq!(
        run(r#"
        const set = fn[]() -> nil { g = 5; loose = dynamic(); };
        var g = 1;
        var loose = 2;
        fn dynamic() { "text" }
        fn main() {
            (set)();
            io::println($"{need(g)} {loose}")!!;
        }
        "#),
        "5 text\n"
    );
}

#[test]
fn a_forward_write_is_constrained_without_resolver_ordering() {
    // The project resolver checks `g` before the closure that writes it; a
    // program compiled directly is checked in declaration order.
    for (write, expected) in [
        ("dyn_nil()", "dynamic"),
        ("nil", "declared as int"),
        ("\"text\"", "declared as int"),
    ] {
        let source = format!(
            "const clear = fn[]() -> nil {{ g = {write}; }}; var g = 1;
             fn dyn_nil() {{ nil }} fn main() -> int {{ (clear)(); g }}"
        );
        let parsed = frontend::parse("forward.cog", &source);
        assert!(parsed.diagnostics.is_empty(), "{source}");
        let error = match cog::codegen::compile(&parsed.program) {
            Ok(_) => panic!("accepted: {source}"),
            Err(error) => error.message,
        };
        assert!(error.contains(expected), "{source}\n{error}");
    }
}

#[test]
fn diagnostics_wait_for_the_instances_that_widen_a_global() {
    assert_eq!(
        run(r#"
        var g = 0;
        var cached = find();
        fn find() -> Node? { nil }
        fn set[T: type](tag: T, value) { g = value; }
        fn drop[T: type](tag: T, value) { cached = value; }
        fn main() {
            set(0, true);
            drop(0, node());
            if g { io::println(cached.value)!!; }
        }
        "#),
        "3\n"
    );
    // An error beside the instances does not stop them from being checked.
    rejects(
        "var g = 0; fn set[T: type + eq::Eq[T]](tag: T, value) { g = value; }
            fn f() { set(unknown, true); set(Node(1, nil), 2); const text: str = 1; }",
        "unknown",
    );
    // Errors that no instance removes are still reported.
    rejects(
        "var g = 0; fn set[T: type](tag: T, value) { g = value; }
            fn f() { set(0, true); const text: str = 1; }",
        "declared as str",
    );
    rejects(
        "var g = 0; fn set[T: type](tag: T, value: int) { g = value; }
            fn f() { set(0, 1); if g {} }",
        "condition",
    );
}

#[test]
fn only_the_globals_that_receive_dynamic_values_widen_in_long_chains() {
    let mut body = String::new();
    for index in 0..20 {
        body += &format!("var g{index} = 0;\n");
    }
    for index in (1..20).rev() {
        body += &format!("fn copy{index}() {{ g{index} = g{}; }}\n", index - 1);
    }
    body += "fn write(v) { g0 = v; }\n";
    // Written, but never with a dynamic value.
    body += "var solo = 0; fn bump() { solo += 1; } fn read() -> int { solo }\n";
    assert_eq!(
        run(&format!(
            "{body} fn main() {{ bump(); io::println(need(read()))!!; }}"
        )),
        "1\n"
    );
}

#[test]
fn match_guard_writes_join_with_the_failed_pattern() {
    rejects_nil(&[
        "fn f(s: State) -> int { var x: int? = nil; match s { State::Idle if (match 0 { _ => { x = 5; false } }) => 0, _ => x } }",
        "fn f(s: State) -> int { var x: int? = 5; match s { State::Idle if (match 0 { _ => { x = nil; false } }) => 0, _ => x } }",
        "fn f(c: bool) -> int { var x: int? = 5; match c { _ if (match 0 { _ => { x = nil; false } }) => 0, _ => x } }",
        "fn f(s: State) -> int { var x: int? = nil; match s { State::Idle if (match 0 { _ => { x = 5; false } }) => {}, _ => {} } x }",
    ]);
}

#[test]
fn try_and_catch_see_the_writes_of_a_partial_body() {
    rejects_nil(&[
        "fn f() -> int { var x: int? = 5; try { x = nil; fails(); x = 1; } catch(e) { return x; } 0 }",
        "fn f() -> int { var x: int? = nil; try { x = fails(); } catch(e) { return x; } 0 }",
        "fn f() -> int { var x: int? = nil; try { fails(); x = 5; } catch(e) {} x }",
        "fn f() -> int { var x: int? = nil; try {} catch(e) { x = 5; } x }",
        "fn f() -> int { var x: int? = 5; try {} catch(e) {} ; try { x = nil; } catch(e) {} x }",
    ]);
}

#[test]
fn loops_drop_the_proofs_of_bindings_they_write() {
    rejects_nil(&[
        "fn f(c: bool) -> int { var x: int? = nil; while c { x = 5; } x }",
        "fn f() -> int { var x: int? = nil; for i in 0..0 { x = 5; } x }",
        "fn f(items: int[]) -> int { var x: int? = nil; for i in items { x = i; } x }",
        "fn f(items: int[]) -> int { var x: int? = nil; for i in items, j in 0..3 { x = i; } x }",
        "fn f(c: bool) -> int { var x: int? = 5; while c { need(x); x = nil; } 0 }",
        "fn f(c: bool) -> int { var x: int? = 5; while (match 0 { _ => { need(x); c } }) { x = nil; } 0 }",
        "fn f() -> int { var x: int? = 5; for i in 0..2 { need(x); x = nil; } 0 }",
        "fn f(c: bool) -> int { var x: int? = 5; while c { x = nil; } x }",
        "fn f(c: bool) -> int { var x: int? = 5; while c { x = nil; continue; } x }",
        "fn f() -> int { var x: int? = 5; while true { x = nil; break; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; while true { if c { break; } x = 5; break; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; while true { c && (match 0 { _ => { break; } }); x = 5; break; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; while true { if c { x = 5; break; } break; } x }",
        "fn f(c: bool) -> int { var x: int? = 5; while c { for i in 0..2 { need(x); } x = nil; } 0 }",
    ]);
}

#[test]
fn a_mutable_capture_loses_its_proof_at_every_call_and_await() {
    const CLEAR: &str = "var x: int? = 5; const clear = fn[var x]() -> nil { x = nil; };";
    for tail in [
        "(clear)(); x",
        "x = 6; (clear)(); x",
        "x = 6; touch(); x",
        "x = 6; apply(clear); x",
        "x = 6; [1].append((clear)()); x",
        "x = 6; const same = node() == node(); x",
        "x = 6; if true { defer { (clear)(); } } x",
        "x = 6; if flag() { (clear)(); } x",
        "x = 6; for i in 0..1 { (clear)(); } x",
    ] {
        rejects_nil(&[&format!(
            "fn apply(f: fn() -> nil) {{ (f)(); }}
             extend Node with eq::Eq[Node] {{ fn equals(self, other: Node) -> bool {{ true }} }}
             fn f() -> int {{ {CLEAR} {tail} }}"
        )]);
    }
    rejects_nil(&[
        // The closure's own proofs end at its calls too.
        "fn f() { var x: int? = nil; const clear = fn[var x]() -> nil { x = nil; };
            const g = fn[var x, clear]() -> int { x = 5; (clear)(); x }; }",
        "@async fn wait() {} @async fn f() -> int { var x: int? = 5;
            const clear = fn[var x]() -> nil { x = nil; }; x = 6; await wait(); x }",
        // A default and a field default are checked with their own captures.
        "fn f(v: int = match 0 { _ => { var x: int? = 5; const c = fn[var x]() -> nil { x = nil; }; (c)(); x } }) {}",
        "struct S { v: int = match 0 { _ => { var x: int? = 5; const c = fn[var x]() -> nil { x = nil; }; (c)(); x } } }",
    ]);
}

#[test]
fn an_immutable_capture_keeps_the_value_it_copied() {
    assert_eq!(
        run(r#"
        fn main() {
            var x: int? = 5;
            const read = fn[x]() -> int { x };
            x = nil;
            io::println((read)())!!;
        }
        "#),
        "5\n"
    );
}

#[test]
fn a_deferred_assignment_disables_narrowing() {
    rejects_nil(&[
        "fn f() -> int { var x: int? = nil; defer { x = nil; } x = 5; x }",
        "fn f() -> int { var x: int? = 5; defer { x = nil; } x }",
        "fn f() -> int { var x: int? = nil; if true { defer { x = nil; } x = 5; } x }",
        "fn f() -> int { var x: int? = nil; defer { x = 5; } x }",
        "fn f() -> int { var x: int? = nil; if true { defer { x = 5; } } x }",
    ]);
}

#[test]
fn fields_and_elements_are_not_narrowed() {
    rejects_nil(&[
        "fn f(n: Node) -> int { var m: Node = n; m.next = node(); m.next.value }",
        "fn f() -> int { var values: int?[] = [nil]; values[0] = 5; values[0] }",
    ]);
}

#[test]
fn a_global_is_narrowed_only_until_the_next_call() {
    assert_eq!(
        run(r#"
        var current: int? = 5;
        fn main() {
            current = 6;
            const six = need(current);
            if current == nil { current = load(); }
            const same = need(current);
            io::println(six + same)!!;
        }
        "#),
        "12\n"
    );
    const GLOBAL: &str = "var g: int? = 5; fn clear() -> nil { g = nil; }
        fn clears() -> bool { g = nil; false }";
    rejects_nil(&[
        // A declared global type is not narrowed by its initializer.
        "var g: int? = 5; fn f() -> int { g }",
        "const g: int? = 5; fn f() -> int { g }",
        "var g: int? = nil; fn set() { g = 5; } fn f() -> int { set(); g }",
        &format!("{GLOBAL} fn f() -> int {{ g = 6; clear(); g }}"),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; touch(); g }}"),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; [1].len(); g }}"),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; const h = clear; (h)(); g }}"),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; if true {{ defer {{ clear(); }} }} g }}"),
        &format!(
            "{GLOBAL} fn f() -> int {{ g = 6; defer {{ g = nil; }} if true {{ defer {{}} }} g }}"
        ),
        &format!("{GLOBAL} fn f(c: bool) -> int {{ g = 6; while c {{ clear(); }} g }}"),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; for i in 0..1 {{ need(g); clear(); }} 0 }}"),
        &format!(
            "{GLOBAL} @async fn wait() {{}} @async fn f() -> int {{ g = 6; await wait(); g }}"
        ),
        &format!("{GLOBAL} fn f() -> int {{ g = 6; if flag() && clears() {{ return 0; }} g }}"),
        // A guard may rebind the global that the match already evaluated.
        &format!(
            "{GLOBAL} fn f() -> int {{ g = 6; match g {{ nil => 0, _ if clears() => 0, _ => g }} }}"
        ),
        &format!("{GLOBAL} fn f() -> int {{ match g {{ _ if clears() => 0, int => g, _ => 0 }} }}"),
        // A default runs only for the calls that omit its argument.
        "var g: int? = nil; fn f(a: int = match 0 { _ => { g = 5; 1 } }) -> int { g }",
        "var g: int? = nil; fn f(a: int = match 0 { _ => { g = 5; 1 } }, b: int = need(g)) {}",
        "var g: int? = nil; const h: int = match 0 { _ => { g = 5; 1 } }; struct S { v: int = need(g) }",
    ]);
}

const COUNTDOWN: &str = r#"
var g: int? = 5;
struct Countdown { left: int }
extend Countdown with iter::IntoIterator[Countdown, int] {
    fn into_iter(self) -> Countdown { g = nil; self }
}
extend Countdown with iter::Iterator[int] {
    fn next(mut self) -> bool { g = nil; self.left -= 1; self.left >= 0 }
    fn current(self) -> int { self.left }
}
"#;

#[test]
fn iteration_protocol_calls_end_global_proofs() {
    rejects_nil(&[
        &format!("{COUNTDOWN} fn f() -> int {{ g = 6; for i in Countdown(2) {{}} g }}"),
        &format!("{COUNTDOWN} fn f() -> int {{ g = 6; for i in Countdown(2) {{ need(g); }} 0 }}"),
        &format!("{COUNTDOWN} fn f() {{ g = 6; for i in Countdown(2), j in 0..need(g) {{}} }}"),
    ]);
}

#[test]
fn an_unannotated_global_var_takes_its_initializer_type() {
    assert_eq!(
        run(r#"
        var count = 0;
        var current = State::Idle();
        var cached = find();
        var items = [1];
        fn find() -> Node? { nil }
        fn lookup() -> int {
            if cached == nil { cached = node(); }
            cached.value
        }
        fn main() {
            count += 2;
            current = State::Busy(count);
            items.append(lookup());
            match current {
                State::Idle => {},
                State::Busy(job) => io::println(need(job) + need(items[1]) + need(count))!!,
            }
        }
        "#),
        "7\n"
    );
    for (body, expected) in [
        ("var g = 0; fn f() { g = \"text\"; }", "declared as int"),
        ("var g = 0; fn f() { g = nil; }", "declared as int"),
        ("var g = 0; fn f() -> str { g }", "declared as str"),
        ("var g = [1]; fn f() { g.append(\"text\"); }", "int"),
        ("var g = nil; fn f() { g = 3; }", "nullable type `T?`"),
        ("fn f() { var l = nil; l = 3; }", "nullable type `T?`"),
        ("var g = maybe(); fn f() -> int { g }", "int?"),
        (
            "fn find() -> Node? { nil } var g = find(); fn f() -> int { g.value }",
            "may be `nil`",
        ),
        (
            "fn find() -> Node? { nil } var g = find(); const v = g.value;",
            "may be `nil`",
        ),
        (
            "fn find() -> Node? { nil } var g = find(); fn f() -> int { if g == nil { return 0; } touch(); g.value }",
            "may be `nil`",
        ),
    ] {
        rejects(body, expected);
    }
}

#[test]
fn a_dynamic_write_anywhere_makes_the_global_dynamic() {
    // Readers declared before and after the writer see the dynamic type.
    for body in [
        "var g = 0; fn read() -> int { need(g) } fn write(v) { g = v; }",
        "var g = 0; fn write(v) { g = v; } fn read() -> int { need(g) }",
        "var g = 0; fn read() -> int { need(g) } fn write(v) { g += v; }",
        "var g = 0; fn read() -> int { need(g) } struct S {}
            extend S { fn write(self, v) { g = v; } }",
        "var g = 0; fn read() -> int { need(g) }
            fn write(v) { const set = fn[v]() -> nil { g = v; }; }",
        "var g = 0; fn read() -> int { need(g) }
            fn write[T: type](tag: T, v) { g = v; } fn call() { write(1, \"x\"); }",
        "var g = 0; fn read() -> int { need(g) } const other: int = match 0 { _ => { g = dynamic(); 1 } };
            fn dynamic() { 1 }",
        "var g = 0; fn read() -> int { need(g) } fn write() { g = 1 / 0; g = unknown(); }
            fn unknown() { 1 }",
        "var g = fails_dynamically(); fn fails_dynamically() { 1 } fn read() -> int { need(g) }",
    ] {
        rejects(body, "dynamic");
    }
    // Known contradictory writes stay errors, as for a local `var`.
    rejects(
        "var g = 0; fn write(v) { g = v; g = \"text\"; }",
        "declared as int",
    );
    assert_eq!(
        run(r#"
        var g = 0;
        fn describe(value) -> str { $"{value}" }
        fn write(value) { g = value; }
        fn main() {
            write("text");
            io::println(describe(g))!!;
            g = 4;
            io::println(g)!!;
        }
        "#),
        "text\n4\n"
    );
}

#[test]
fn demotion_follows_chains_of_globals_to_a_fixed_point() {
    // Written from the last link to the first, so each pass finds one more.
    for length in [3, 20] {
        let mut body = String::new();
        for index in 0..length {
            body += &format!("var g{index} = 0;\n");
        }
        for index in (1..length).rev() {
            body += &format!("fn copy{index}() {{ g{index} = g{}; }}\n", index - 1);
        }
        body += "fn write(v) { g0 = v; }\n";
        let last = length - 1;
        rejects(
            &format!("{body} fn read() -> int {{ need(g{last}) }}"),
            "dynamic",
        );
        assert_eq!(
            run(&format!(
                "{body} fn main() {{ write(\"x\"); {} io::println(g{last})!!; }}",
                (1..length)
                    .map(|index| format!("copy{index}();"))
                    .collect::<String>()
            )),
            "x\n"
        );
    }
}

#[test]
fn a_generic_instance_that_demotes_a_global_restarts_the_expansion() {
    // The instance writing `g` exists only after the first expansion round, and
    // demoting `g` must not leave other call sites on a stale instance.
    assert_eq!(
        run(r#"
        var g = 0;
        var other = 0;
        fn store[T: type](tag: T, v) { g = v; }
        fn forward[T: type](tag: T) { other = g; }
        fn same[T: type](value: T) -> T { value }
        fn main() {
            io::println(same(1) + same(2))!!;
            store(1, "x");
            forward(true);
            io::println(same("s"))!!;
            store(2.0, 'c');
            io::println($"{g} {other} {same(false)}")!!;
        }
        "#),
        "3\ns\nc x false\n"
    );
    rejects(
        "var g = 0; fn read() -> int { need(g) } fn store[T: type](tag: T, v) { g = v; }
            fn call() { store(1, 2); }",
        "dynamic",
    );
    // Only instances write: a bounded template that is probed but never
    // instantiated, or whose probe cannot type a value, demotes nothing.
    assert_eq!(
        run(r#"
        var g = 0;
        struct Item { size: int }
        extend Item with eq::Eq[Item] {
            fn equals(self, other: Item) -> bool { self.size == other.size }
        }
        fn unused[T: type + eq::Eq[T]](tag: T, v) { g = v; }
        fn add[T: type + eq::Eq[T]](items: T[]) { g += items.len(); }
        fn main() {
            add([Item(1)]);
            io::println(need(g))!!;
        }
        "#),
        "1\n"
    );
}

struct Directory(PathBuf);

impl Directory {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "cog-narrowing-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        for (name, text) in files {
            std::fs::write(root.join(name), text).unwrap();
        }
        Self(root)
    }

    fn compile(&self) -> Result<cog::backend::CompiledProgram, String> {
        let loaded =
            project::load(&self.0, None, false).map_err(|errors| frontend::render(&errors))?;
        project::compile(loaded.program, loaded.diagnostics, &loaded.names)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const STORE: &str = r#"
public var slot: int? = 1;
public var total = 0;
public fn clear() { slot = nil; }
"#;

#[test]
fn writes_from_other_modules_reach_global_types_and_proofs() {
    let main = |body: &str| {
        Directory::new(&[
            ("store.cog", STORE),
            (
                "main.cog",
                &format!(
                    "@!include(\"std\") use io; use store; fn need(v: int) -> int {{ v }}\n{body}"
                ),
            ),
        ])
    };
    let narrowed =
        main("fn main() { store::slot = 4; io::println(need(store::slot))!!; store::total = 2; }");
    assert_eq!(execute(&narrowed.compile().unwrap()), "4\n");
    let cleared =
        main("fn main() { store::slot = 4; store::clear(); io::println(need(store::slot))!!; }");
    assert!(cleared.compile().unwrap_err().contains("int?"));
    let demoted =
        main("fn write(v) { store::total = v; } fn main() { io::println(need(store::total))!!; }");
    assert!(demoted.compile().unwrap_err().contains("dynamic"));
    let mismatched = main("fn main() { store::total = \"text\"; }");
    assert!(
        mismatched
            .compile()
            .unwrap_err()
            .contains("declared as int")
    );
}
