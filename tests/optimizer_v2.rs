use cog::instruction::Instruction;
use cog::{bytecode, project, sdk};

fn compile(body: &str) -> cog::backend::CompiledProgram {
    project::compile_source(
        "optimizer.cog",
        &format!("@!include(\"std\")\nuse io;\n{body}"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

fn execute(program: &cog::backend::CompiledProgram, jit: bool) -> Vec<u8> {
    let bytes = bytecode::encode(program).unwrap();
    let program = sdk::Engine::new().decode(&bytes).unwrap();
    let mut output = Vec::new();
    let mut context = sdk::RunContext::new(&mut output).with_jit(jit);
    program.run_in(&mut context).unwrap();
    drop(context);
    output
}

fn function<'a>(
    program: &'a cog::backend::CompiledProgram,
    name: &str,
) -> (usize, &'a [Instruction]) {
    let (&start, _) = program
        .functions
        .iter()
        .find(|(_, n)| *n == name || n.ends_with(&format!("::{name}")))
        .unwrap();
    let end = program
        .callables
        .range(start + 1..)
        .next()
        .map_or(program.instructions.len(), |(&entry, _)| entry);
    (start, &program.instructions[start..end])
}

#[test]
fn scalar_assignment_preserves_constants_through_array_context() {
    let program = compile(
        r#"
        fn work() {
            var value = 2;
            value = 3;
            if value == 3 { io::println("correct")!!; }
            else { io::println("unreachable")!!; }
        }
        fn main() { work(); }
        "#,
    );
    let (_, code) = function(&program, "work");
    assert!(!code.iter().any(|op| matches!(op, Instruction::Push(cog::value::Value::Str(s)) if s.to_string() == "unreachable")));
    for jit in [false, true] {
        assert_eq!(execute(&program, jit), b"correct\n");
    }
}

#[test]
fn discarded_scalar_literals_do_not_leave_stack_operations() {
    let program = compile(
        r#"
        @inline("never") fn work(flag: bool) {
            if flag { 123456; } else { 654321; }
            io::println("done")!!;
        }
        fn main() { work(true); work(false); }
        "#,
    );
    let (_, code) = function(&program, "work");
    assert!(!code.iter().any(|op| matches!(
        op,
        Instruction::Push(cog::value::Value::Int(123456 | 654321))
    )));
    for jit in [false, true] {
        assert_eq!(execute(&program, jit), b"done\ndone\n");
    }
}

#[test]
fn inlined_branch_keeps_error_values_distinct_from_propagation() {
    let source = r#"
        fn step(x: int) -> int {
            if x >= 0 {
                const shifted = x + 2;
                shifted * 3
            } else {
                const shifted = x - 2;
                shifted * 5
            }
        }
        @inline("never") fn input(i: int) -> int {
            if i == 3 { 9223372036854775807 } else { i - 2 }
        }
        fn work() {
            defer { io::println(99); }
            for i in 0..4 {
                try { io::println(step(input(i)!!)); }
                catch (error) { io::println(error.error_kind()); }
            }
        }
        fn main() { work(); }
    "#;
    let optimized = compile(source);
    let reference = compile(&source.replace("fn step", "@inline(\"never\") fn step"));
    let (entry, _) = function(&optimized, "step");
    let (_, code) = function(&optimized, "work");
    assert!(
        !code
            .iter()
            .any(|op| matches!(op, Instruction::Call(target, _) if *target == entry))
    );
    let expected = execute(&reference, false);
    assert_eq!(expected, b"-20\n-15\n6\nOverflow\n99\n");
    for jit in [false, true] {
        assert_eq!(execute(&optimized, jit), expected);
        assert_eq!(execute(&reference, jit), expected);
    }
}

#[test]
fn names_specialize_only_when_all_paths_agree() {
    let program = compile(
        r#"
        var seen = 0;
        @inline("never") fn add(x: int) -> int {
            seen += 1;
            x + 1
        }
        @inline("never") fn sub(x: int) -> int {
            seen += 10;
            x - 1
        }
        fn stable(n: int) -> int {
            const target = add;
            var total = 0;
            for i in 0..n { total += (target)(i)!!; }
            total
        }
        fn changing(n: int) -> int {
            var target = add;
            var total = 0;
            for i in 0..n {
                total += (target)(i)!!;
                target = sub;
            }
            total
        }
        fn main() {
            io::println(stable(5)!!)!!;
            io::println(changing(5)!!)!!;
            io::println(seen)!!;
        }
        "#,
    );
    let (entry, _) = function(&program, "add");
    let (_, stable) = function(&program, "stable");
    let (_, changing) = function(&program, "changing");
    assert!(
        stable
            .iter()
            .any(|op| matches!(op, Instruction::Call(target, 1) if *target == entry))
    );
    assert!(
        !stable
            .iter()
            .any(|op| matches!(op, Instruction::CallValue(_)))
    );
    assert!(
        changing
            .iter()
            .any(|op| matches!(op, Instruction::CallValue(1)))
    );
    for jit in [false, true] {
        assert_eq!(execute(&program, jit), b"15\n7\n46\n");
    }
}

#[test]
fn a_specialized_recursive_call_keeps_the_frame_limit() {
    let body = r#"
        @inline("never") fn descend(n: int) -> int {
            if n == 0 { 0 } else { RECURSE }
        }
        fn main() { io::println(descend(30)!!)!!; }
    "#;
    let reference = body.replace("RECURSE", "descend(n - 1)!!");
    // The block introduces a stable named value without changing recursion.
    let specialized = body.replace("RECURSE", "const next = descend; (next)(n - 1)!!");
    let limits = sdk::Limits {
        max_call_frames: Some(8),
        ..sdk::Limits::default()
    };
    let mut errors = Vec::new();
    for source in [reference, specialized] {
        let artifact = compile(&source);
        let (_, code) = function(&artifact, "descend");
        assert!(
            !code
                .iter()
                .any(|op| matches!(op, Instruction::CallValue(_)))
        );
        for jit in [false, true] {
            let engine = sdk::Engine::new();
            let program = engine
                .decode(&bytecode::encode(&artifact).unwrap())
                .unwrap();
            let mut output = Vec::new();
            let error = program
                .run_in(
                    &mut sdk::RunContext::new(&mut output)
                        .with_jit(jit)
                        .with_limits(limits),
                )
                .unwrap_err();
            assert!(error.message().contains("call stack"), "{error}");
            assert!(output.is_empty());
            errors.push(error.kind());
        }
    }
    assert!(errors.windows(2).all(|pair| pair[0] == pair[1]));
}

fn calls_helper(program: &cog::backend::CompiledProgram, code: &[Instruction], name: &str) -> bool {
    let (entry, _) = function(program, name);
    code.iter()
        .any(|op| matches!(op, Instruction::Call(target, _) if *target == entry))
}

/// Compiles a source twice, with every `HELPER` marker allowing and then
/// forbidding inlining, and checks that both artifacts print the same output.
fn inline_differential(
    body: &str,
    expected: &str,
) -> (cog::backend::CompiledProgram, cog::backend::CompiledProgram) {
    let optimized = compile(&body.replace("HELPER", "@inline"));
    let reference = compile(&body.replace("HELPER", "@inline(\"never\")"));
    for program in [&optimized, &reference] {
        for jit in [false, true] {
            assert_eq!(
                String::from_utf8(execute(program, jit)).unwrap(),
                expected,
                "jit={jit}\n{}",
                program.disassemble()
            );
        }
    }
    (optimized, reference)
}

#[test]
fn inlined_callees_read_global_constants_of_every_scalar_kind() {
    let (optimized, reference) = inline_differential(
        r#"
        const INT = 100;
        const UNSIGNED: uint = 3;
        const BIG: bigint = 123456789012345678901234567890;
        const RATIO = 1.5;
        const FLAG = true;
        const MARK = 'x';
        HELPER fn add(x: int) -> int { x + INT }
        HELPER fn unsigned(x: uint) -> uint { x + UNSIGNED }
        HELPER fn big(x: bigint) -> bigint { x + BIG }
        HELPER fn ratio(x: float) -> float { x * RATIO }
        HELPER fn flag(x: bool) -> bool { if FLAG { x } else { !x } }
        HELPER fn mark(x: char) -> bool { x == MARK }
        fn work(n: int, u: uint, b: bigint, f: float, t: bool, c: char) {
            io::println(add(n))!!;
            io::println(unsigned(u))!!;
            io::println(big(b))!!;
            io::println(ratio(f))!!;
            io::println(flag(t))!!;
            io::println(mark(c))!!;
        }
        fn main() { work(1, 2, 3, 2.0, false, 'x'); }
        "#,
        "101\n5\n123456789012345678901234567893\n3\nfalse\ntrue\n",
    );
    let work = function(&optimized, "work").1;
    for name in ["add", "unsigned", "big", "ratio", "flag", "mark"] {
        assert!(calls_helper(
            &reference,
            function(&reference, "work").1,
            name
        ));
        assert!(!calls_helper(&optimized, work, name), "{name}: {work:?}");
    }
    assert!(
        !work
            .iter()
            .any(|op| matches!(op, Instruction::LoadGlobal(_)))
    );
}

#[test]
fn inlined_global_constants_ignore_caller_locals_and_respect_callee_shadowing() {
    let (optimized, _) = inline_differential(
        r#"
        const K = 5;
        const OTHER = 7;
        HELPER fn plain(x: int) -> int { x + K }
        HELPER fn parameter(K: int) -> int { K + OTHER }
        HELPER fn before_binding(x: int) -> int {
            const seen = K;
            const K = x + 1000;
            seen * 10000 + K
        }
        HELPER fn nested(x: int) -> int {
            const inner = if x > 0 {
                const K = x * 2;
                K
            } else {
                0
            };
            inner * 100 + K
        }
        fn work(n: int) {
            const K = 900;
            const OTHER = 800;
            io::println(plain(n) + K)!!;
            io::println(parameter(OTHER))!!;
            io::println(before_binding(n))!!;
            io::println(nested(n))!!;
            io::println(plain(plain(n)))!!;
        }
        fn main() { work(2); }
        "#,
        "907\n807\n51002\n405\n12\n",
    );
    for name in ["plain", "parameter", "before_binding", "nested"] {
        assert!(
            !calls_helper(&optimized, function(&optimized, "work").1, name),
            "{name}"
        );
    }
}

#[test]
fn callees_reading_mutable_or_unfolded_globals_stay_direct_calls() {
    let (optimized, _) = inline_differential(
        r#"
        var counter: int = 1;
        const TEXT = "t";
        const FAILED = 1 / 0;
        HELPER fn mutable(x: int) -> int { x + counter }
        HELPER fn text(x: int) -> bool { TEXT == "t" }
        HELPER fn failed(x: int) -> int { x + FAILED }
        fn work(n: int) {
            io::println(mutable(n))!!;
            counter = 10;
            io::println(mutable(n))!!;
            io::println(text(n))!!;
            io::println(failed(n).error_kind())!!;
        }
        fn main() { work(2); }
        "#,
        "3\n12\ntrue\nDivisionByZero\n",
    );
    let (_, work) = function(&optimized, "work");
    for name in ["mutable", "text", "failed"] {
        let (entry, _) = function(&optimized, name);
        assert!(
            work.iter()
                .any(|op| matches!(op, Instruction::Call(target, 1) if *target == entry)),
            "{name}"
        );
    }
}

#[test]
fn global_initializers_and_overflow_keep_their_behavior_when_constants_inline() {
    let source = r#"
        const LIMIT = 9223372036854775807;
        HELPER fn above(x: int) -> int { x + LIMIT }
        const START = above(0);
        fn work(n: int) {
            defer { io::println("cleanup")!!; }
            io::println(START == LIMIT)!!;
            HANDLE
        }
        fn main() { work(1); }
    "#;
    let handled = "try { io::println(above(n)); }\n\
                   catch (error) { io::println(error.error_kind())!!; }";
    let (optimized, _) = inline_differential(
        &source.replace("HANDLE", handled),
        "true\nOverflow\ncleanup\n",
    );
    assert!(!calls_helper(
        &optimized,
        function(&optimized, "work").1,
        "above"
    ));
    // The Error origin keeps naming the callee as an inline frame.
    let failing = source.replace("HANDLE", "io::println(above(n)!!)!!;");
    let mut traces = Vec::new();
    for marker in ["@inline", "@inline(\"never\")"] {
        let program = compile(&failing.replace("HELPER", marker));
        let program = bytecode::decode(&bytecode::encode(&program).unwrap()).unwrap();
        let mut output = Vec::new();
        let mut context =
            cog::runtime::RuntimeContext::new(&mut output, cog::runtime::VmCapabilities::default());
        let error = cog::interpreter::run_with_context(&program, &mut context).unwrap_err();
        assert_eq!(error.kind(), "Overflow");
        let trace = context
            .last_runtime_diagnostic()
            .unwrap()
            .provenance
            .as_ref()
            .unwrap();
        traces.push(
            std::iter::once(&trace.origin)
                .chain(&trace.callers)
                .map(|frame| frame.function.clone())
                .collect::<Vec<_>>(),
        );
        drop(context);
        assert_eq!(output, b"true\ncleanup\n");
    }
    assert_eq!(traces[0], traces[1]);
    assert!(
        traces[0]
            .iter()
            .any(|name| name.as_deref() == Some("above")),
        "{:?}",
        traces[0]
    );
}

#[test]
fn inlined_constants_resolve_in_the_callee_module() {
    let directory =
        std::env::temp_dir().join(format!("cog-optimizer-modules-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.cog"),
        "const SECRET = 40;\n\
         public const SHARED = 2;\n\
         @inline public fn answer(x: int) -> int { x + SECRET + SHARED }\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("main.cog"),
        "@!include(\"std\")\n\
         use io;\n\
         use config;\n\
         const SECRET = 1000;\n\
         const SHARED = 2000;\n\
         fn work(n: int) { io::println(config::answer(n))!!; \
         io::println(SECRET + SHARED + n)!!; }\n\
         fn main() { work(0); }\n",
    )
    .unwrap();
    let loaded = project::load(&directory, None, false)
        .unwrap_or_else(|errors| panic!("{}", cog::frontend::render(&errors)));
    let program = project::compile(loaded.program, loaded.diagnostics, &loaded.names).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    let (_, work) = function(&program, "work");
    assert!(
        !calls_helper(&program, work, "answer"),
        "{}",
        program.disassemble()
    );
    for jit in [false, true] {
        assert_eq!(execute(&program, jit), b"42\n3000\n");
    }
}

#[test]
fn guard_clauses_inline_with_the_same_values_errors_and_cleanup() {
    let (optimized, reference) = inline_differential(
        r#"
        var trace = 0;
        const LIMIT = 10;
        @inline("never") fn mark(x: int) -> int { trace = trace * 10 + x; x }
        HELPER fn clamp(x: int) -> int { if x < 0 { return 0; } x * 3 + 100 }
        HELPER fn bounded(x: int) -> int {
            if x < 0 { const flipped = 0 - x; return flipped; }
            const next = x + 1;
            if next > LIMIT { return LIMIT; };
            return next * 2;
        }
        HELPER fn fragile(x: int) -> int { if x > 1 { return 100 / (x - x); } x }
        HELPER fn divide(x: int) -> int { if x < 0 { return 0; } 100 / x }
        HELPER fn first(a: int, b: int) -> int { if true { return a; } b }
        HELPER fn second(a: int, b: int) -> int { if false { return a; } b }
        // Two functions keep each caller within the JIT size limit.
        @inline("never") fn values(i: int) {
            io::println(clamp(i))!!;
            io::println(bounded(i * 7))!!;
            io::println(first(mark(1), mark(2)) + second(mark(3), mark(4)))!!;
        }
        @inline("never") fn failures(i: int) {
            // A failed condition is the value of the whole call.
            io::println(clamp(1 / 0).error_kind())!!;
            io::println(try { fragile(i + 1) } catch (error) { -1 })!!;
            io::println(try { divide(i) + clamp(100 / i) } catch (error) { -2 })!!;
        }
        fn work(n: int) {
            defer { io::println(trace)!!; }
            for i in -1..n {
                values(i);
                failures(i);
            }
            io::println(divide(0).error_kind())!!;
        }
        fn main() { work(2); }
        "#,
        "0\n7\n5\nDivisionByZero\n0\n0\n\
         100\n2\n5\nDivisionByZero\n1\n-2\n\
         103\n16\n5\nDivisionByZero\n-1\n500\n\
         DivisionByZero\n123412341234\n",
    );
    for (caller, names) in [
        ("values", &["clamp", "bounded", "first", "second"][..]),
        ("failures", &["clamp", "fragile", "divide"]),
        ("work", &["divide"]),
    ] {
        for name in names {
            let (_, before) = function(&reference, caller);
            assert!(calls_helper(&reference, before, name), "{caller} {name}");
            let (_, after) = function(&optimized, caller);
            assert!(!calls_helper(&optimized, after, name), "{caller} {name}");
        }
    }
}

#[test]
fn nested_calls_inline_with_the_same_order_values_and_errors() {
    let (optimized, reference) = inline_differential(
        r#"
        var trace = 0;
        const STEP = 3;
        @inline("never") fn mark(x: int) -> int { trace = trace * 10 + x; x }
        HELPER fn leaf(x: int) -> int { 100 / x + STEP }
        HELPER fn pair(a: int, b: int) -> int { a * 100 + b }
        HELPER fn middle(x: int) -> int { pair(leaf(x), leaf(x + 1)) }
        HELPER fn outer(x: int) -> int { middle(x) + leaf(2) }
        HELPER fn swapped(a: int, b: int) -> int { pair(b, a) }
        fn work(n: int) {
            const STEP = 1000;
            for i in -1..n {
                io::println(outer(i + STEP - 1000))!!;
                io::println(swapped(mark(1), mark(2)))!!;
                io::println(try { outer(100 / i) } catch (error) { -1 })!!;
            }
            io::println(middle(0).error_kind())!!;
            io::println(trace)!!;
        }
        fn main() { work(2); }
        "#,
        "Error: division by zero\n201\n255\n\
         Error: division by zero\n201\n-1\n\
         10406\n201\n456\n\
         DivisionByZero\n121212\n",
    );
    let work = function(&optimized, "work").1;
    for name in ["leaf", "pair", "middle", "outer", "swapped"] {
        assert!(!calls_helper(&optimized, work, name), "{name}: {work:?}");
    }
    assert!(calls_helper(
        &reference,
        function(&reference, "work").1,
        "outer"
    ));
}

#[test]
fn recursive_unsupported_and_oversized_nested_calls_stay_calls() {
    let (optimized, _) = inline_differential(
        r#"
        HELPER fn factorial(n: int) -> int {
            if n <= 1 { return 1; }
            n * factorial(n - 1)
        }
        HELPER fn even(n: int) -> bool { if n == 0 { return true; } odd(n - 1) }
        HELPER fn odd(n: int) -> bool { if n == 0 { return false; } even(n - 1) }
        HELPER fn wraps_recursion(n: int) -> int { factorial(n) + 1 }
        @inline("never") fn kept(n: int) -> int { n + 1 }
        HELPER fn wraps_kept(n: int) -> int { kept(n) + 1 }
        HELPER fn wide(n: int) -> int { n + n + n + n + n + n + n + n }
        HELPER fn too_wide(n: int) -> int { wide(n) + wide(n) + wide(n) }
        HELPER fn effect(n: int) -> int { if n > 0 { io::println(n)!!; return n; } 0 }
        fn work(n: int) {
            io::println(factorial(n))!!;
            io::println(even(n))!!;
            io::println(wraps_recursion(n))!!;
            io::println(wraps_kept(n))!!;
            io::println(too_wide(n))!!;
            io::println(effect(n))!!;
        }
        fn main() { work(4); }
        "#,
        "24\ntrue\n25\n6\n96\n4\n4\n",
    );
    let work = function(&optimized, "work").1;
    for name in [
        "factorial",
        "even",
        "wraps_recursion",
        "wraps_kept",
        "too_wide",
        "effect",
    ] {
        assert!(calls_helper(&optimized, work, name), "{name}: {work:?}");
    }
}

#[test]
fn guard_and_nested_inlining_never_push_a_caller_past_the_jit_size_limit() {
    // The documented limit of native code. Enough calls that inlining them all
    // would exceed it, while the function with calls stays below it.
    const JIT_LIMIT: usize = 512;
    let calls = (0..22)
        .map(|offset| format!("sum += clamp(i + {offset});\n"))
        .collect::<String>();
    let (optimized, reference) = inline_differential(
        &r#"
        HELPER fn clamp(x: int) -> int { if x < 0 { return 0; } x * 3 + 100 }
        HELPER fn twice(x: int) -> int { x * 2 }
        fn big(n: int) -> int {
            var sum = 0;
            for i in 0..n {
                CALLS
                sum += twice(i);
            }
            sum
        }
        fn small(n: int) -> int { clamp(n) + clamp(0 - 1) }
        fn main() { io::println(big(3))!!; io::println(small(3))!!; }
        "#
        .replace("CALLS", &calls),
        "8883\n109\n",
    );
    let (_, big) = function(&optimized, "big");
    let (_, baseline) = function(&reference, "big");
    assert!(baseline.len() <= JIT_LIMIT, "{}", baseline.len());
    assert!(big.len() <= JIT_LIMIT, "{}", big.len());
    assert!(calls_helper(&optimized, big, "clamp"), "{big:?}");
    // Other inlining in the same function, and wider inlining elsewhere, stay.
    assert!(!calls_helper(&optimized, big, "twice"), "{big:?}");
    let (_, small) = function(&optimized, "small");
    assert!(!calls_helper(&optimized, small, "clamp"), "{small:?}");
}

#[test]
fn nested_inline_frames_keep_the_error_origin_and_callers() {
    let source = r#"
        HELPER fn leaf(x: int) -> int { if x == 0 { return 100 / x; } x }
        HELPER fn outer(x: int) -> int { leaf(x) + 1 }
        fn work(n: int) { io::println(outer(n)!!)!!; }
        fn main() { work(0); }
    "#;
    let mut traces = Vec::new();
    for marker in ["@inline", "@inline(\"never\")"] {
        let program = compile(&source.replace("HELPER", marker));
        let program = bytecode::decode(&bytecode::encode(&program).unwrap()).unwrap();
        for jit in [false, true] {
            let mut output = Vec::new();
            let mut context = cog::runtime::RuntimeContext::new(
                &mut output,
                cog::runtime::VmCapabilities::default(),
            );
            context.configure_jit(jit, None, false);
            let error = cog::interpreter::run_with_context(&program, &mut context).unwrap_err();
            assert_eq!(error.kind(), "DivisionByZero");
            let trace = context
                .last_runtime_diagnostic()
                .unwrap()
                .provenance
                .as_ref()
                .unwrap();
            traces.push(
                std::iter::once(&trace.origin)
                    .chain(&trace.callers)
                    // Columns differ because the markers differ in length.
                    .map(|frame| {
                        let line = frame.location.as_ref().map(|location| location.line);
                        (frame.function.clone(), line)
                    })
                    .collect::<Vec<_>>(),
            );
        }
    }
    assert!(
        traces.windows(2).all(|pair| pair[0] == pair[1]),
        "{traces:?}"
    );
    assert!(traces[0].len() >= 3, "{traces:?}");
}

#[test]
fn nested_calls_resolve_in_the_callee_module() {
    let directory =
        std::env::temp_dir().join(format!("cog-optimizer-nested-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.cog"),
        "const OFFSET = 40;\n\
         @inline fn shift(x: int) -> int { x + OFFSET }\n\
         @inline public fn answer(x: int) -> int { shift(x) + 2 }\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("main.cog"),
        "@!include(\"std\")\n\
         use io;\n\
         use config;\n\
         @inline fn shift(x: int) -> int { x * 1000 }\n\
         fn work(n: int) { const shift = 7; io::println(config::answer(n))!!; \
         io::println(shift + n)!!; }\n\
         fn main() { work(1); }\n",
    )
    .unwrap();
    let loaded = project::load(&directory, None, false)
        .unwrap_or_else(|errors| panic!("{}", cog::frontend::render(&errors)));
    let program = project::compile(loaded.program, loaded.diagnostics, &loaded.names).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    let (_, work) = function(&program, "work");
    assert!(
        !work.iter().any(|op| matches!(op, Instruction::Call(..))
            && !matches!(op, Instruction::Call(target, _)
                if program.functions[target].contains("println"))),
        "{}",
        program.disassemble()
    );
    for jit in [false, true] {
        assert_eq!(execute(&program, jit), b"43\n8\n");
    }
}
