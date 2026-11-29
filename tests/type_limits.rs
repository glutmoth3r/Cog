//! Repeated declarations can double an inferred type each time. The compiler
//! bounds the types it infers and reports the excess instead of exhausting
//! memory.
use cog::{bytecode, interpreter, project};

const PRELUDE: &str = r#"@!include("std")
use io;
struct Box[T: type] { value: T }
struct Pair[A: type, B: type] { first: A, second: B }
fn pair[T: type](value: T) -> (T, T) { (value, value) }
"#;

fn source(body: &str) -> String {
    format!("{PRELUDE}\n{body}")
}

fn compile_error(body: &str) -> String {
    project::compile_source("types.cog", &source(body))
        .err()
        .unwrap_or_else(|| panic!("expected a compile error"))
}

fn run(body: &str) -> String {
    let compiled =
        project::compile_source("types.cog", &source(body)).unwrap_or_else(|e| panic!("{e}"));
    let decoded = bytecode::decode(&bytecode::encode(&compiled).unwrap()).unwrap();
    let mut output = Vec::new();
    interpreter::run_with(&decoded, &mut output).unwrap();
    String::from_utf8(output).unwrap()
}

/// `count` declarations `x0`, `x1`, ..., each applying `step` to its
/// predecessor, which `@` names.
fn chain(count: usize, first: &str, step: &str) -> String {
    let mut chain = format!("const x0 = {first};\n");
    for index in 1..count {
        let value = step.replace('@', &format!("x{}", index - 1));
        chain.push_str(&format!("const x{index} = {value};\n"));
    }
    chain
}

fn rejects(body: &str, message: &str) -> String {
    let error = compile_error(body);
    assert!(
        error.contains(&format!("error[E4003]: {message}")),
        "{error}"
    );
    assert!(error.contains("help: "), "{error}");
    assert_eq!(error.matches("error[E4003]").count(), 1, "{error}");
    // Neither the report nor what follows it prints a huge type.
    assert!(error.len() < 64 * 1024, "{} bytes", error.len());
    error
}

const TOO_LARGE: &str = "inferred type has more than 10000 parts";
const TOO_DEEP: &str = "inferred type nests more than 256 levels";
const TOO_MUCH: &str = "large inferred types have more than 4000000 parts in total";

#[test]
fn doubling_declarations_are_diagnostics() {
    for (first, step) in [
        ("1", "(@, @)"),
        ("1", "([@], [@])"),
        ("1", "(@, (@, 1))"),
        ("[1]", "[(@, @)]"),
        ("1", "pair(@)"),
        ("1", "Pair(@, @)"),
        ("1", "Box((@, @))"),
        ("1", "(fn[@]() -> int { 0 }, @, @)"),
    ] {
        let body = format!("fn main() {{\n{}}}", chain(40, first, step));
        rejects(&body, TOO_LARGE);
    }
    rejects(&chain(40, "1", "(@, @)"), TOO_LARGE);
}

#[test]
fn large_types_within_the_limit_compile_and_run() {
    // `x12` has 8191 parts.
    let body = format!(
        "fn main() {{\n{} const (left, right) = x12; io::println(len(right))!!; }}",
        chain(13, "1", "(@, @)")
    );
    assert_eq!(run(&body), "2\n");
    let body = format!(
        "fn main() {{\n{} io::println(len(x255))!!; }}",
        chain(256, "1", "[@]")
    );
    assert_eq!(run(&body), "1\n");
    // A struct names its shape, so its type stays one part.
    let body = format!(
        "struct Node {{ left: Node?, right: Node? }}\nfn main() {{\n{} const left = x39.left; if left != nil {{ io::println(\"shared\")!!; }} }}",
        chain(40, "Node(nil, nil)", "Node(@, @)")
    );
    assert_eq!(run(&body), "shared\n");
}

#[test]
fn deeply_nested_inferred_types_are_diagnostics() {
    for count in [257, 20_000] {
        let body = format!("fn main() {{\n{}}}", chain(count, "1", "[@]"));
        rejects(&body, TOO_DEEP);
    }
}

#[test]
fn diagnostics_elide_the_rest_of_a_long_type() {
    let body = format!(
        "fn main() {{\n{} const text: str = x12; }}",
        chain(13, "1", "(@, @)")
    );
    let error = compile_error(&body);
    assert!(error.contains("error[E2001]"), "{error}");
    assert!(error.contains("..."), "{error}");
    assert!(error.len() < 4096, "{} bytes", error.len());
}

#[test]
fn many_uses_of_a_large_type_exhaust_the_total() {
    let declarations = chain(13, "1", "(@, @)");
    let uses: String = (0..2000)
        .map(|index| format!("const u{index} = x12;\n"))
        .collect();
    rejects(&format!("fn main() {{\n{declarations}{uses}}}"), TOO_MUCH);
    let wide = vec!["x12"; 20_000].join(", ");
    rejects(
        &format!("fn main() {{\n{declarations} const wide = ({wide});\n}}"),
        TOO_MUCH,
    );
    // A signature repeats a large type argument.
    let parameters = vec!["T"; 2000].join(", ");
    rejects(
        &format!(
            "fn many[T: type](value: T) -> ({parameters}) {{ crash(\"unused\") }}\nfn main() {{\n{declarations} many(x12);\n}}"
        ),
        TOO_MUCH,
    );
}

/// Comparing nested instances once cost the fourth power of their depth, which
/// took tens of seconds here before the annotation limit was even reached.
#[test]
fn nested_generic_constructors_are_compared_in_reasonable_time() {
    let deep = format!("fn main() {{\n{}}}", chain(240, "1", "Box(@)"));
    let started = std::time::Instant::now();
    let error = compile_error(&deep);
    assert!(
        error.contains("error[E4003]: compiler type depth limit exceeded"),
        "{error}"
    );
    assert!(started.elapsed().as_secs() < 15, "{:?}", started.elapsed());
    // Nested instances still differ by the nullability of their arguments.
    let error = compile_error(
        "fn main() { const present: Box[Box[int]] = Box(Box(1)); const other: Box[Box[int?]] = present; }",
    );
    assert!(error.contains("`other` declared as"), "{error}");
}

#[test]
fn a_generic_body_repeating_a_large_argument_is_not_built() {
    let uses: String = (0..2000)
        .map(|index| format!("const c{index}: T = value;\n"))
        .collect();
    let error = compile_error(&format!(
        "fn many[T: type](value: T) {{\n{uses}}}\nfn main() {{\n{} many(x12);\n}}",
        chain(13, "1", "(@, @)")
    ));
    assert!(
        error.contains("error[E4003]: compiler specialization allocation budget exceeded"),
        "{error}"
    );
}

/// Every later use of a rejected type would otherwise fail for no reason of its
/// own.
#[test]
fn a_rejected_type_causes_no_follow_on_type_errors() {
    for (first, step) in [
        ("1", "(@, @)"),
        ("1", "[@]"),
        ("1", "pair(@)"),
        ("1", "Box((@, @))"),
        ("[1]", "[@, @]"),
    ] {
        let body = format!(
            "fn main() {{\n{}
                var a = [x299]; a.append(1);
                const b = [x299, 1];
                var m = []; m.append(x299);
                const t = (x299, 1).0;
                const q = x299 + 1;
                const r: int = x299;
                const again = Box(pair(x299));
            }}",
            chain(300, first, step)
        );
        let error = compile_error(&body);
        assert!(error.contains("error[E4003]: inferred type"), "{error}");
        assert!(!error.contains("error[E200"), "{step}: {error}");
    }
}

#[test]
fn other_type_errors_are_still_reported_beside_a_rejected_type() {
    let body = format!(
        "fn main() {{ const wrong: str = 1;\n{} const late: str = 2; }}",
        chain(40, "1", "(@, @)")
    );
    let error = compile_error(&body);
    assert!(error.contains("`wrong` declared as str"), "{error}");
    assert!(error.contains("`late` declared as str"), "{error}");
}
