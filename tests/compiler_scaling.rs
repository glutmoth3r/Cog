//! Adversarial source sizes which once overflowed the compiler stack or ran
//! without bound. Accepted programs are also run through an artifact round trip.
use cog::{bytecode, interpreter, project};

fn source(body: &str) -> String {
    format!("@!include(\"std\") use io; use err::Error;\n{body}")
}

fn compile_error(body: &str) -> String {
    project::compile_source("scaling.cog", &source(body))
        .err()
        .unwrap_or_else(|| panic!("expected a compile error"))
}

fn run(body: &str) -> String {
    let compiled =
        project::compile_source("scaling.cog", &source(body)).unwrap_or_else(|e| panic!("{e}"));
    let decoded = bytecode::decode(&bytecode::encode(&compiled).unwrap()).unwrap();
    let mut output = Vec::new();
    interpreter::run_with(&decoded, &mut output).unwrap();
    String::from_utf8(output).unwrap()
}

#[test]
fn self_expanding_default_values_are_diagnostics() {
    for body in [
        "struct S { a: int = S().a } fn main() { S(); }",
        "struct S { a: S = S() } fn main() {}",
        "fn f(a: int = f()) -> int { a } fn main() { f(); }",
        "fn f(a: int = g()) -> int { a } fn g(b: int = f()) -> int { b } fn main() {}",
        "fn f(g: fn() -> int = fn() -> int { f() }) -> int { 7 } fn main() { f(); }",
    ] {
        let error = compile_error(body);
        assert!(
            error.contains("error[E4003]: default value expands itself recursively"),
            "{body}: {error}"
        );
    }
}

#[test]
fn default_values_may_call_their_owner_when_they_supply_the_default() {
    let output = run(r#"
        fn f(a: int = f(a: 4)) -> int { a }
        struct Node { value: int = f(), next: int = Leaf().value }
        struct Leaf { value: int = 2 }
        fn main() { const node = Node(); io::println($"{f()} {node.value} {node.next}"); }
    "#);
    assert_eq!(output, "4 4 2\n");
}

/// A call to `f0` which expands `depth` default values inside each other.
fn default_chain(depth: usize) -> String {
    let last = depth - 1;
    let mut chain = String::new();
    for index in 0..last {
        chain.push_str(&format!(
            "fn f{index}(a: int = f{}()) -> int {{ a }}\n",
            index + 1
        ));
    }
    chain.push_str(&format!(
        "fn f{last}(a: int = 9) -> int {{ a }}\nfn main() {{ io::println(f0()); }}"
    ));
    chain
}

#[test]
fn default_values_nest_up_to_the_depth_limit() {
    assert_eq!(run(&default_chain(64)), "9\n");
    for depth in [65, 4000] {
        let error = compile_error(&default_chain(depth));
        assert!(
            error.contains("error[E4003]: default value expansion depth limit exceeded"),
            "{depth}: {error}"
        );
    }
}

/// Test threads have 2 MiB of stack, and an unoptimized compiler needs a
/// clear margin below that for the deepest accepted nesting.
#[test]
fn the_deepest_default_values_leave_a_stack_margin() {
    let output = std::thread::Builder::new()
        .stack_size(1280 * 1024)
        .spawn(|| run(&default_chain(64)))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(output, "9\n");
}

#[test]
fn exponential_default_expansions_are_diagnostics() {
    let mut tree = String::new();
    for index in 0..30 {
        let next = index + 1;
        tree.push_str(&format!(
            "struct S{index} {{ a: S{next} = S{next}(), b: S{next} = S{next}() }}\n"
        ));
    }
    tree.push_str("struct S30 { a: int = 1 }\nfn main() { S0(); }");
    let error = compile_error(&tree);
    assert!(
        error.contains("default value expansion work limit exceeded"),
        "{error}"
    );
}

#[test]
fn many_defers_run_in_reverse_order() {
    let count = 600;
    let mut body = String::from("fn main() { var order = 0; defer { io::println(order); }\n");
    for index in 0..count {
        body.push_str(&format!(
            "defer {{ if order == {} {{ order += 1; }} }}\n",
            count - 1 - index
        ));
    }
    body.push('}');
    assert_eq!(run(&body), format!("{count}\n"));
}

#[test]
fn repeated_propagation_inside_cleanups_is_a_diagnostic() {
    for count in [70, 600] {
        let body = format!(
            "fn main() {{ {} }}",
            "defer { io::println(1)!!; } ".repeat(count)
        );
        let error = compile_error(&body);
        assert!(
            error.contains("error[E4003]: deferred cleanup expansion limit exceeded"),
            "{error}"
        );
    }
    let output = run("fn main() { defer { io::println(1)!!; } defer { io::println(2)!!; } }");
    assert_eq!(output, "2\n1\n");
}

#[test]
fn exits_repeating_cleanups_stop_at_the_instruction_limit() {
    let body = format!(
        "fn main() {{ var x = 0; const stop = x == 1; {} }}",
        "defer { x += 1; } if stop { return; } ".repeat(300)
    );
    let error = compile_error(&body);
    assert!(
        error.contains("exceeds the bytecode instruction limit"),
        "{error}"
    );
}

#[test]
fn effects_cross_a_long_call_chain() {
    let count = 1500;
    let mut chain = String::new();
    for index in 0..count {
        chain.push_str(&format!(
            "fn f{index}(items: int[]) {{ f{}(items); }}\n",
            index + 1
        ));
    }
    chain.push_str(&format!(
        "fn f{count}(items: int[]) {{ items.append(2); }}\n"
    ));
    let accepted =
        format!("{chain}fn main() {{ var items = [1]; f0(items); io::println(items); }}");
    assert_eq!(run(&accepted), "[1, 2]\n");
    let rejected = format!("{chain}fn main() {{ const items = [1]; f0(items); }}");
    let error = compile_error(&rejected);
    assert!(
        error.contains("cannot mutate through const/read-only access from `items`"),
        "{error}"
    );
}

#[test]
fn reversed_global_chains_initialize_in_dependency_order() {
    let count = 1500;
    let mut globals = String::new();
    for index in 0..count {
        globals.push_str(&format!("const g{index}: int = g{};\n", index + 1));
    }
    let accepted = format!("{globals}const g{count}: int = 7;\nfn main() {{ io::println(g0); }}");
    assert_eq!(run(&accepted), "7\n");

    let cyclic = format!("{globals}const g{count}: int = g0;\nfn main() {{}}");
    let error = compile_error(&cyclic);
    assert!(
        error.contains("cyclic global initialization: g0 -> g1 -> ")
            && error.contains(" -> ... -> ")
            && error.contains(&format!("g{count} -> g0")),
        "{error}"
    );
    assert!(error.len() < 4096, "{}", error.len());
}

#[test]
fn long_integer_literals_keep_their_exact_signed_values() {
    // Long enough for the decimal conversion to split the digits several times.
    let digits = "9182736450".repeat(900);
    let separated = ["91827364509182736450"; 450].join("_");
    let output = run(&format!(
        r#"
        fn main() {{
            io::println({digits});
            io::println(-{separated});
            io::println({digits} + -{digits});
            io::println(-9223372036854775808);
            io::println(-9223372036854775809);
            io::println(18446744073709551615);
            io::println(-18446744073709551616);
            const hex: bigint = -0x1_0000_0000_0000_0000;
            io::println(hex);
        }}
        "#
    ));
    assert_eq!(
        output,
        format!(
            "{digits}\n-{digits}\n0\n-9223372036854775808\n-9223372036854775809\n\
             18446744073709551615\n-18446744073709551616\n-18446744073709551616\n"
        )
    );
}

/// An unoptimized lexer once took one stack frame per `_` in a literal.
#[test]
fn many_digit_separators_do_not_overflow_the_stack() {
    let separated = "_0".repeat(20_000);
    let output = run(&format!(
        r#"
        fn main() {{
            io::println(0{separated}7);
            io::println(0x0{separated}f);
            io::println(0{separated}1.5{separated}e0{separated}1);
            io::println(1{separated} > 0);
        }}
        "#
    ));
    assert_eq!(output, "7\n15\n15\ntrue\n");
}

#[test]
fn long_json_integers_keep_their_exact_signed_values() {
    // Long enough for the decimal conversion to split the digits several times.
    let digits = "9182736450".repeat(900);
    let output = run(&format!(
        r#"
        use json;
        fn main() {{
            const text = "[{digits},-{digits},-9223372036854775809,18446744073709551616]";
            io::println(json::stringify(json::parse(text)!!)!!);
        }}
        "#
    ));
    assert_eq!(
        output,
        format!("[{digits},-{digits},-9223372036854775809,18446744073709551616]\n")
    );
}

#[test]
fn large_bigint_constant_chains_are_computed_at_run_time() {
    let mut body = String::from("const a0: bigint = 99999999999999999999;\n");
    for index in 1..30 {
        let previous = index - 1;
        body.push_str(&format!(
            "const a{index}: bigint = a{previous} * a{previous};\n"
        ));
    }
    // Folding the whole chain would need hundreds of millions of digits. Only
    // the artifact is built here; running it is up to the host's limits.
    let compiled =
        project::compile_source("scaling.cog", &source(&format!("{body}fn main() {{}}")))
            .unwrap_or_else(|e| panic!("{e}"));
    let encoded = bytecode::encode(&compiled).unwrap();
    assert!(encoded.len() < 1 << 20, "{}", encoded.len());

    let output = run(r#"
        const a: bigint = 99999999999999999999;
        const b: bigint = a * a;
        fn main() { io::println(b * b); }
    "#);
    assert_eq!(
        output,
        format!(
            "{}\n",
            num_bigint::BigInt::from(99999999999999999999_u128).pow(4)
        )
    );
}
