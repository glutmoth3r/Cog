//! An Error scrutinee of a `match` that has no arm for it, and an Error in a
//! pattern guard of a `match` or `when`, behave like an Error condition of an
//! `if`: a value expression yields the Error, and a statement passes it to the
//! enclosing `catch` or returns it.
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

const PARITY: [(&str, &str); 2] = [(PROGRAM, EXPECTED), (GUARD_PROGRAM, GUARD_EXPECTED)];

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
    assert_phases_agree(
        BODY,
        &[
            "seen_value",
            "seen_statement",
            "seen_nested",
            "seen_branch",
            "caught",
        ],
        "error\nerror\nerror\nerror\nerror\nerror\nerror\nerror\n3\n3\n",
    );
}

/// Runs every case of `body` at run time and at compile time. `PHASE` and
/// `PREFIX` in the body distinguish the two copies.
fn assert_phases_agree(body: &str, cases: &[&str], expected: &str) {
    let phase =
        |attribute: &str, prefix: &str| body.replace("PHASE", attribute).replace("PREFIX", prefix);
    let folded: String = cases
        .iter()
        .map(|case| format!("@comptime const FOLDED_{case} = comptime_{case}();\n"))
        .collect();
    let prints: String = cases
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
    assert_eq!(run(&source), expected);
}

/// Every result is printed through `show`, which names an Error.
const GUARD_PROGRAM: &str = r#"@!include("std")
use io;
use err;
use err::Error;
struct Point { x: int }
fn broken() -> bool { [true][3] }
fn show(value: int) {
    when value is Error { io::println("error")!!; } else { io::println(value)!!; }
}
fn matched() -> int {
    match Point(1) { Point if broken() => { io::println("arm")!!; }, _ => { io::println("other")!!; } }
    io::println("unreachable")!!;
    1
}
fn partial() -> int {
    when Point(1) is Point if broken() { io::println("arm")!!; }
    io::println("unreachable")!!;
    2
}
fn alternative() -> int {
    when Point(1) is Point if broken() { io::println("arm")!!; } else { io::println("else")!!; };
    io::println("unreachable")!!;
    3
}
fn caught() -> int {
    try {
        when Point(1) is Point if broken() { io::println("arm")!!; }
        io::println("unreachable")!!;
        0
    } catch(failure) { 4 }
}
fn match_caught() -> int {
    try {
        match 1 { _ if broken() => {}, _ => {} }
        io::println("unreachable")!!;
        0
    } catch(failure) { 5 }
}
fn catch_arm() -> int {
    try { const lost = [1][3]; 0 } catch(failure) {
        when Point(1) is Point if broken() {}
        io::println("unreachable")!!;
        6
    }
}
fn branch() -> int {
    if true { when Point(1) is Point if broken() {} }
    io::println("unreachable")!!;
    7
}
fn nested_arm() -> int {
    match 0 { _ => { when Point(1) is Point if broken() {} } }
    io::println("unreachable")!!;
    8
}
// The arm tails of a statement `when` are statements too.
fn when_tail() -> int {
    when Point(0) is Point { when Point(1) is Point if broken() {} }
    io::println("unreachable")!!;
    9
}
fn when_if_tail() -> int {
    when Point(0) is Point { if broken() {} }
    io::println("unreachable")!!;
    9
}
fn when_else_tail() -> int {
    when Point(0) is int {} else { if broken() {} };
    io::println("unreachable")!!;
    9
}
fn when_tail_caught() -> int {
    try {
        when Point(0) is Point { when 1 is int { if broken() {} } }
        io::println("unreachable")!!;
        0
    } catch(failure) { 18 }
}
fn when_value_tail() -> int {
    const picked: int? = when 1 is int { if broken() { 1 } else { 2 } };
    io::println("when value continues")!!;
    picked ?? 0
}
fn looped() -> int {
    for index in 0..2 { when index is int if broken() { continue; } }
    io::println("unreachable")!!;
    10
}
fn value() -> int {
    const picked: int = match 1 { _ if broken() => 1, _ => 2 };
    io::println("value continues")!!;
    picked
}
fn partial_value() -> int {
    const picked: int? = when Point(1) is Point if broken() { 1 } else { 2 };
    io::println("partial value continues")!!;
    picked ?? 0
}
fn value_caught() -> int {
    try {
        const picked = match 1 { _ if broken() => 1, _ => 2 };
        io::println("unreachable")!!;
        picked
    } catch(failure) { 12 }
}
fn all_return(flag: bool) -> int {
    match flag { _ if broken() => { return 0; }, _ => { return 1; } };
}
fn all_return_partial(point: Point) -> int {
    when point is Point if [false, true][point.x] { return 13; } else { return 14; };
}
fn assigned(index: int) -> int {
    var picked: int? = nil;
    match index { _ if [true, false][index] => { picked = 15; }, _ => { picked = 16; } }
    picked
}
fn inspected() -> int {
    try {
        io::println(err::kind(if broken() { return 0; } else { return 1; }))!!;
        io::println(err::message(match 1 { _ if broken() => { return 0; }, _ => { return 1; } }))!!;
        17
    } catch(failure) { 0 }
}
fn main() {
    show(matched());
    show(partial());
    show(alternative());
    show(caught());
    show(match_caught());
    show(catch_arm());
    show(branch());
    show(nested_arm());
    show(when_tail());
    show(when_if_tail());
    show(when_else_tail());
    show(when_tail_caught());
    show(when_value_tail());
    show(looped());
    show(value());
    show(partial_value());
    show(value_caught());
    show(all_return(true));
    show(all_return_partial(Point(0)));
    show(all_return_partial(Point(1)));
    show(all_return_partial(Point(2)));
    show(assigned(0));
    show(assigned(1));
    show(assigned(2));
    show(inspected());
}
"#;

const GUARD_EXPECTED: &str = "error\nerror\nerror\n4\n5\nerror\nerror\nerror\nerror\nerror\nerror\n18\n\
    when value continues\nerror\nerror\n\
    value continues\nerror\npartial value continues\nerror\n12\nerror\n14\n13\n\
    error\n15\n16\nerror\nIndexOutOfBounds\nindex 3 out of bounds (length 1)\n17\n";

#[test]
fn a_guard_error_leaves_a_statement_and_is_the_value_of_an_expression() {
    assert_eq!(run(GUARD_PROGRAM), GUARD_EXPECTED);
}

#[test]
fn a_statement_guard_error_runs_the_exited_defers() {
    assert_eq!(
        run(r#"@!include("std")
        use io;
        use err::Error;
        fn broken() -> bool { [true][3] }
        fn returned() -> int {
            defer { io::println("returned cleanup")!!; }
            when 1 is int if broken() {}
            io::println("unreachable")!!;
            1
        }
        fn caught() -> int {
            try {
                defer { io::println("caught cleanup")!!; }
                match 1 { _ if broken() => {}, _ => {} }
                io::println("unreachable")!!;
                0
            } catch(failure) { 2 }
        }
        fn deferred() -> int {
            defer {
                when 1 is int if broken() {}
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
fn hot_guard_errors_agree_between_the_vm_and_the_jit() {
    assert_eq!(
        run(r#"@!include("std")
        use io;
        fn total(index: int) -> int {
            var sum = 0;
            when index is int if [true, false, true][index % 4] { sum = 2; } else { sum = 1; }
            sum
        }
        fn main() {
            var sum = 0;
            var failed = 0;
            for index in 0..40000 {
                try { sum += total(index); } catch(failure) { failed += 1; }
            }
            io::println($"{sum} {failed}")!!;
        }
        "#),
        "50000 10000\n"
    );
}

#[test]
fn only_a_statement_guard_error_skips_the_following_code() {
    let program = |body: &str| {
        format!(
            "@!include(\"std\") use err; use err::Error; fn broken() -> bool {{ [true][3] }}\n{body} fn main() {{}}"
        )
    };
    for body in [
        // A value continues with the Error, so it proves nothing.
        "fn f(c: bool) -> int { var x: int? = nil; const y = match c { _ if broken() => { x = 1; 0 }, _ => { x = 2; 0 } }; x }",
        // A partial `when` continues when the pattern or the guard fails.
        "fn f(c: bool) -> int { var x: int? = nil; when c is bool if broken() { x = 1; } x }",
        "fn f(c: bool) -> int { when c is bool if broken() { return 1; } }",
        // The arm tails of a value `when` are values.
        "fn f(c: bool) -> int { var x: int? = nil; const y = when c is bool { if broken() { x = 1; 0 } else { x = 2; 0 } } else { x = 3; 0 }; x }",
        // A statement `when` still continues when nothing matches.
        "fn f(c: bool) -> int { var x: int? = nil; when c is bool { if broken() { x = 1; } else { x = 2; } } x }",
        // An inspected Error has a value even inside `try`.
        "fn f() -> int { try { err::kind(if broken() { return 1; } else { return 2; }); } catch(e) { return 3; } }",
        "fn f() -> int { try { err::message(if broken() { return 1; } else { return 2; }); } catch(e) { return 3; } }",
        "fn f() -> int { try { err::kind(match 1 { _ if broken() => { return 1; }, _ => { return 2; } }); } catch(e) { return 3; } }",
    ] {
        let error = project::compile_source("guards.cog", &program(body))
            .err()
            .unwrap_or_else(|| panic!("accepted: {body}"));
        assert!(error.contains("error[E2001]"), "{body}\n{error}");
    }
    for body in [
        "fn f(c: bool) -> int { match c { _ if broken() => { return 1; }, _ => { return 2; } }; }",
        "fn f(c: bool) -> int { when c is bool if broken() { return 1; } else { return 2; }; }",
        "fn f(c: bool) -> int { try { match c { _ if broken() => { return 1; }, _ => { return 2; } }; } catch(e) { return 3; } }",
        "fn f(c: bool) -> int { var x: int? = nil; when c is bool if broken() { x = 1; } else { x = 2; } x }",
        // So are the arm tails of a statement `when`.
        "fn f(c: bool) -> int { var x: int? = nil; when c is bool { if broken() { x = 1; } else { x = 2; } } else { x = 3; } x }",
        "fn f(c: bool) -> int { var x: int? = nil; when c is bool { when c is bool if broken() { x = 1; } else { x = 2; } } else { x = 3; } x }",
        "fn f(c: bool) -> int { when c is bool { if broken() { return 1; } else { return 2; } } else { return 3; }; }",
        "fn f(c: bool) -> int { var x: int? = nil; try { match c { _ if broken() => { x = 1; }, _ => { x = 2; } } x } catch(e) { 0 } }",
    ] {
        compile(&program(body));
    }
}

#[test]
fn compile_time_evaluation_treats_a_guard_error_like_the_vm() {
    const BODY: &str = r#"
    PHASE fn PREFIXbroken() -> bool { [true][3] }
    PHASE fn PREFIXmatched() -> int { match 1 { _ if PREFIXbroken() => {}, _ => {} } 1 }
    PHASE fn PREFIXpartial() -> int { when 1 is int if PREFIXbroken() {} 2 }
    PHASE fn PREFIXbranch() -> int { if true { when 1 is int if PREFIXbroken() {} } 3 }
    PHASE fn PREFIXnested_arm() -> int { match 0 { _ => { when 1 is int if PREFIXbroken() {} } } 4 }
    PHASE fn PREFIXwhen_tail() -> int { when 1 is int { when 1 is int if PREFIXbroken() {} } 5 }
    PHASE fn PREFIXwhen_else() -> int { when 1 is bool {} else { if PREFIXbroken() {} }; 5 }
    PHASE fn PREFIXwhen_value() -> str {
        const picked = when 1 is int { if PREFIXbroken() { 1 } else { 2 } };
        when picked is Error { "error value" } else { "value" }
    }
    PHASE fn PREFIXcaught() -> int {
        try { when 1 is int if PREFIXbroken() {} return 0; } catch(failure) { return 7; }
        9
    }
    PHASE fn PREFIXvalue() -> str {
        const picked = match 1 { _ if PREFIXbroken() => 1, _ => 2 };
        when picked is Error { "error value" } else { "value" }
    }
    PHASE fn PREFIXseen_matched() -> str { const v = PREFIXmatched(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_partial() -> str { const v = PREFIXpartial(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_branch() -> str { const v = PREFIXbranch(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_nested_arm() -> str { const v = PREFIXnested_arm(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_when_tail() -> str { const v = PREFIXwhen_tail(); when v is Error { "error" } else { "value" } }
    PHASE fn PREFIXseen_when_else() -> str { const v = PREFIXwhen_else(); when v is Error { "error" } else { "value" } }
    "#;
    assert_phases_agree(
        BODY,
        &[
            "seen_matched",
            "seen_partial",
            "seen_branch",
            "seen_nested_arm",
            "seen_when_tail",
            "seen_when_else",
            "when_value",
            "caught",
            "value",
        ],
        &format!(
            "{}error value\nerror value\n7\n7\nerror value\nerror value\n",
            "error\n".repeat(12)
        ),
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a C compiler and the Cog AOT runtime archive"]
fn unmatched_errors_agree_in_aot() {
    for (index, (source, expected)) in PARITY.into_iter().enumerate() {
        let executable =
            std::env::temp_dir().join(format!("cog-match-aot-{index}-{}", std::process::id()));
        cog::native::build_executable(&compile(source), &executable).unwrap();
        let output = std::process::Command::new(&executable).output().unwrap();
        std::fs::remove_file(executable).unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }
}

#[test]
#[ignore = "requires rustc's wasm32-wasip1 target and Node with WASI Preview 1"]
fn unmatched_errors_agree_in_wasi() {
    for (index, (source, expected)) in PARITY.into_iter().enumerate() {
        let artifact =
            std::env::temp_dir().join(format!("cog-match-{index}-{}.wasm", std::process::id()));
        cog::wasm::build_executable(&compile(source), &artifact).unwrap();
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
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }
}
