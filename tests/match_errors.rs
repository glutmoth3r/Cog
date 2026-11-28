//! An Error scrutinee of a `match` that has no arm for it behaves like an Error
//! condition of an `if`: a value `match` yields the Error, and a statement
//! `match` passes it to the enclosing `catch` or returns it.
use cog::{bytecode, interpreter, project};

/// Structs keep the program inside the WASI subset.
const PROGRAM: &str = r#"@!include("std")
use io;
use err::Error;
struct Point { x: int }
fn lost() -> Point { [Point(1)][3] }
fn value() -> int { const picked: int = match lost() { Point => 1 }; picked }
fn statement() -> int {
    match lost() { Point => { io::println("arm")!!; } }
    io::println("unreachable")!!;
    2
}
fn caught() -> int {
    try {
        match lost() { Point => { io::println("arm")!!; } }
        io::println("unreachable")!!;
        0
    } catch(failure) { 3 }
}
fn value_caught() -> int {
    try {
        const picked = match lost() { Point => 1 };
        io::println("unreachable")!!;
        picked
    } catch(failure) { 4 }
}
fn nested() -> int {
    match Point(0) { Point => match lost() { Point => {} } }
    io::println("unreachable")!!;
    5
}
fn looped() -> int {
    for index in 0..2 { match lost() { Point => {} } }
    io::println("unreachable")!!;
    6
}
fn tail() -> int { match lost() { Point => 1 } }
fn covered() -> int { var picked = 0; match Point(8) { Point => { picked = 8; } } picked }
fn wildcard() -> int { match lost() { Point => 0, _ => 9 } }
fn partial() -> int { when lost() is Point { return 0; } 10 }
fn main() {
    const a = value();
    when a is Error { io::println("value error")!!; } else { io::println(a)!!; }
    const b = statement();
    when b is Error { io::println("statement error")!!; } else { io::println(b)!!; }
    io::println(caught())!!;
    io::println(value_caught())!!;
    const c = nested();
    when c is Error { io::println("nested error")!!; } else { io::println(c)!!; }
    const d = looped();
    when d is Error { io::println("loop error")!!; } else { io::println(d)!!; }
    const f = tail();
    when f is Error::IndexOutOfBounds { io::println("tail keeps the cause")!!; }
    else { io::println(f)!!; }
    io::println(covered())!!;
    io::println(wildcard())!!;
    io::println(partial())!!;
}
"#;

const EXPECTED: &str = "value error\nstatement error\n3\n4\nnested error\nloop error\n\
    tail keeps the cause\n8\n9\n10\n";

fn compile(source: &str) -> cog::backend::CompiledProgram {
    project::compile_source("match.cog", source).unwrap_or_else(|error| panic!("{error}"))
}

fn run(source: &str) -> String {
    let encoded = bytecode::encode(&compile(source)).unwrap();
    let mut outputs = [false, true].map(|jit| {
        let program = cog::sdk::Engine::new().decode(&encoded).unwrap();
        let mut output = Vec::new();
        program
            .run_in(&mut cog::sdk::RunContext::new(&mut output).with_jit(jit))
            .unwrap_or_else(|error| panic!("{error}"));
        String::from_utf8(output).unwrap()
    });
    assert_eq!(outputs[0], outputs[1], "the JIT differs from the VM");
    std::mem::take(&mut outputs[0])
}

#[test]
fn an_unmatched_error_leaves_a_statement_and_is_the_value_of_an_expression() {
    assert_eq!(run(PROGRAM), EXPECTED);
}

#[test]
fn an_unmatched_error_statement_runs_the_exited_defers() {
    assert_eq!(
        run(r#"@!include("std")
        use io;
        use err::Error;
        struct Point { x: int }
        fn lost() -> Point { [Point(1)][3] }
        fn returned() -> int {
            defer { io::println("returned cleanup")!!; }
            match lost() { Point => {} }
            io::println("unreachable")!!;
            1
        }
        fn caught() -> int {
            try {
                defer { io::println("caught cleanup")!!; }
                match lost() { Point => {} }
                io::println("unreachable")!!;
                0
            } catch(failure) { 2 }
        }
        fn deferred() -> int {
            defer {
                match lost() { Point => {} }
                io::println("unreachable")!!;
            }
            3
        }
        fn main() {
            const a = returned();
            when a is Error { io::println("returned error")!!; }
            io::println(caught())!!;
            const b = deferred();
            when b is Error::IndexOutOfBounds { io::println("deferred error")!!; }
        }
        "#),
        "returned cleanup\nreturned error\ncaught cleanup\n2\ndeferred error\n"
    );
}

#[test]
fn statement_match_arms_keep_their_defers_loops_and_returns() {
    assert_eq!(
        run(r#"@!include("std")
        use io;
        struct Point { x: int }
        fn visit() -> int {
            var total = 0;
            for index in 0..6 {
                match Point(index) {
                    Point => {
                        defer { total += 100; }
                        if index == 1 { continue; }
                        if index == 4 { break; }
                        total += index;
                    },
                }
                total += 1000;
            }
            match Point(total) {
                Point => {
                    defer { io::println("arm cleanup")!!; }
                    if total > 0 { return total; }
                },
            }
            0
        }
        fn main() { io::println(visit())!!; }
        "#),
        "arm cleanup\n3505\n"
    );
}

#[test]
fn hot_matches_agree_between_the_vm_and_the_jit() {
    assert_eq!(
        run(r#"@!include("std")
        use io;
        struct Point { x: int }
        fn find(index: int) -> Point { [Point(1), Point(2)][index % 3] }
        fn total(index: int) -> int {
            var sum = 0;
            match find(index) { Point => { sum = 1; } }
            sum
        }
        fn main() {
            var sum = 0;
            var failed = 0;
            for index in 0..30000 {
                try { sum += total(index); } catch(failure) { failed += 1; }
            }
            io::println($"{sum} {failed}")!!;
        }
        "#),
        "20000 10000\n"
    );
}

#[test]
fn a_global_initializer_stops_on_an_unmatched_error_statement() {
    let program = compile(
        r#"@!include("std")
        use io;
        struct Point { x: int }
        fn lost() -> Point { [Point(1)][3] }
        const first: int = match 0 { _ => { match lost() { Point => {} } 1 } };
        fn main() { io::println(first)!!; }
        "#,
    );
    let program = bytecode::decode(&bytecode::encode(&program).unwrap()).unwrap();
    let mut output = Vec::new();
    let result = interpreter::run_with(&program, &mut output);
    assert!(
        result.is_err() || output.is_empty(),
        "{result:?} {output:?}"
    );
}

#[test]
fn compile_time_evaluation_treats_an_unmatched_error_like_the_vm() {
    const BODY: &str = r#"
    PHASE fn PREFIXlost() -> Point { [Point(1)][3] }
    PHASE fn PREFIXvalue() -> int { const picked: int = match PREFIXlost() { Point => 1 }; picked }
    PHASE fn PREFIXstatement() -> int { match PREFIXlost() { Point => {} } 2 }
    PHASE fn PREFIXnested() -> int { match Point(0) { Point => match PREFIXlost() { Point => {} } } 5 }
    PHASE fn PREFIXbranch() -> int { if true { match PREFIXlost() { Point => {} } } 6 }
    PHASE fn PREFIXcaught() -> int {
        try { match PREFIXlost() { Point => {} } return 0; } catch(failure) { return 3; }
        9
    }
    PHASE fn PREFIXseen_value() -> str { const v = PREFIXvalue(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_statement() -> str { const v = PREFIXstatement(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_nested() -> str { const v = PREFIXnested(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_branch() -> str { const v = PREFIXbranch(); when v is Error { "error" } else { "value" } }
    "#;
    const CASES: [&str; 5] = [
        "seen_value",
        "seen_statement",
        "seen_nested",
        "seen_branch",
        "caught",
    ];
    let phase =
        |attribute: &str, prefix: &str| BODY.replace("PHASE", attribute).replace("PREFIX", prefix);
    let folded: String = CASES
        .iter()
        .map(|case| format!("@comptime const FOLDED_{case} = comptime_{case}();\n"))
        .collect();
    let prints: String = CASES
        .iter()
        .map(|case| format!("io::println(runtime_{case}())!!; io::println(FOLDED_{case})!!;\n"))
        .collect();
    let source = format!(
        r#"@!include("std")
        use io;
        use err::Error;
        struct Point {{ x: int }}
        {}
        {}
        {folded}
        fn main() {{ {prints} }}
        "#,
        phase("", "runtime_"),
        phase("@comptime", "comptime_"),
    );
    assert_eq!(
        run(&source),
        "error\nerror\nerror\nerror\nerror\nerror\nerror\nerror\n3\n3\n"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a C compiler and the Cog AOT runtime archive"]
fn unmatched_errors_agree_in_aot() {
    let executable = std::env::temp_dir().join(format!("cog-match-aot-{}", std::process::id()));
    cog::native::build_executable(&compile(PROGRAM), &executable).unwrap();
    let output = std::process::Command::new(&executable).output().unwrap();
    std::fs::remove_file(executable).unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), EXPECTED);
}

#[test]
#[ignore = "requires rustc's wasm32-wasip1 target and Node with WASI Preview 1"]
fn unmatched_errors_agree_in_wasi() {
    let artifact = std::env::temp_dir().join(format!("cog-match-{}.wasm", std::process::id()));
    cog::wasm::build_executable(&compile(PROGRAM), &artifact).unwrap();
    let output = std::process::Command::new("node")
        .arg("--disable-warning=ExperimentalWarning")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/wasm/run.mjs"
        ))
        .arg(&artifact)
        .output()
        .unwrap();
    std::fs::remove_file(artifact).unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), EXPECTED);
}
