//! Every run bounds its call frames by default, in the VM and with the JIT.
//! Embedders raise or remove the bound through the existing limit structures.
use cog::backend::CompiledProgram;
use cog::runtime::{RuntimeContext, RuntimeLimits, VmCapabilities};
use cog::{bytecode, interpreter, project, sdk};
use std::path::{Path, PathBuf};

const DEFAULT_FRAMES: usize = 10_000;

fn compile(source: &str) -> CompiledProgram {
    let program = project::compile_source("frames.cog", &format!("@!include(\"std\")\n{source}"))
        .unwrap_or_else(|error| panic!("{error}"));
    bytecode::decode(&bytecode::encode(&program).unwrap()).unwrap()
}

#[derive(Debug, PartialEq)]
struct Run {
    error: Option<String>,
    diagnostic: Option<String>,
    output: String,
}

/// Runs with the default limits unless `frames` replaces the frame limit.
fn run(
    program: &CompiledProgram,
    jit: bool,
    profile: Option<&Path>,
    frames: Option<Option<usize>>,
) -> Run {
    let mut output = Vec::new();
    let mut context = RuntimeContext::new(&mut output, VmCapabilities::default());
    context.configure_jit(jit, profile, false);
    if let Some(frames) = frames {
        context.limits.max_call_frames = frames;
    }
    let error = interpreter::run_with_context(program, &mut context)
        .err()
        .map(|error| error.to_string());
    let diagnostic = context
        .last_runtime_diagnostic()
        .map(|diagnostic| diagnostic.render(context.last_source_location()));
    drop(context);
    Run {
        error,
        diagnostic,
        output: String::from_utf8(output).unwrap(),
    }
}

#[track_caller]
fn assert_frame_limit(run: &Run) {
    let error = run.error.as_deref().expect("the recursion must be bounded");
    assert_eq!(error, "runtime resource limit: call stack");
}

fn profile_path(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("frames-{name}-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

const RUNAWAY: &str = r#"
    use io;
    fn again(n: int) -> int { again(n + 1) + 1 }
    fn main() { io::println("start")!!; io::println(again(0))!!; }
"#;

#[test]
fn every_embedding_surface_defaults_to_ten_thousand_call_frames() {
    assert_eq!(
        RuntimeLimits::default().max_call_frames,
        Some(DEFAULT_FRAMES)
    );
    assert_eq!(sdk::Limits::default().max_call_frames, Some(DEFAULT_FRAMES));
    assert_eq!(
        RuntimeLimits::restricted_defaults().max_call_frames,
        Some(DEFAULT_FRAMES)
    );
    // The frame limit is the only limit that applies by default.
    let defaults = RuntimeLimits::default();
    assert_eq!(defaults.max_steps, None);
    assert_eq!(defaults.max_operand_values, None);
    assert_eq!(defaults.max_slots, None);
    assert_eq!(defaults.max_heap_objects, None);
}

#[test]
fn runaway_recursion_is_a_recoverable_limit_error_on_every_surface() {
    let program = compile(RUNAWAY);
    for jit in [false, true] {
        let result = run(&program, jit, None, None);
        assert_frame_limit(&result);
        assert_eq!(result.output, "start\n");
    }

    let engine = sdk::Engine::new();
    let program = engine.decode(&bytecode::encode(&program).unwrap()).unwrap();
    for jit in [false, true] {
        let mut output = Vec::new();
        let error = program
            .run_in(&mut sdk::RunContext::new(&mut output).with_jit(jit))
            .unwrap_err();
        assert!(
            error
                .message()
                .contains("runtime resource limit: call stack"),
            "{error}"
        );
    }
    let error = program.run(&mut Vec::new()).unwrap_err();
    assert!(error.message().contains("call stack"), "{error}");
}

#[test]
fn function_values_count_toward_the_default_limit() {
    let program = compile(
        r#"
        struct Step { next: (fn(Step, int) -> int)? }
        fn again(step: Step, n: int) -> int {
            const next = step.next;
            if next != nil { (next)(step, n + 1) + 1 } else { n }
        }
        fn main() { again(Step(again), 0); }
        "#,
    );
    for jit in [false, true] {
        assert_frame_limit(&run(&program, jit, None, None));
    }
}

#[test]
fn the_default_limit_admits_exactly_ten_thousand_frames() {
    // `main` and `descend(n)` through `descend(0)` use `n + 2` frames.
    for (depth, fits) in [(DEFAULT_FRAMES - 2, true), (DEFAULT_FRAMES - 1, false)] {
        let program = compile(&format!(
            r#"
            use io;
            @inline("never") fn descend(n: int) -> int {{
                if n == 0 {{ 0 }} else {{ descend(n - 1) + 1 }}
            }}
            fn main() {{ io::println(descend({depth}))!!; }}
            "#
        ));
        for jit in [false, true] {
            let result = run(&program, jit, None, None);
            if fits {
                assert_eq!(result.error, None, "jit={jit}");
                assert_eq!(result.output, format!("{depth}\n"));
            } else {
                assert_frame_limit(&result);
            }
        }
    }
}

/// A hot loop calling pure recursive callees, entered at the end of a
/// recursion, so the VM, compiled calls and the compiled loop all meet a
/// frame limit somewhere in the swept range.
const NEAR_THE_LIMIT: &str = r#"
    use io;
    @inline("never") fn leaf(n: int) -> int { n + 1 }
    @inline("never") fn chain(n: int) -> int {
        if n <= 0 { leaf(n) } else { chain(n - 1) + 1 }
    }
    @inline("never") fn apply(call: fn(int) -> int, n: int) -> int { (call)(n) }
    @inline("never") fn loops(count: int) -> int {
        var i = 0;
        var sum = 0;
        while i < count { sum += chain(i % 12) + apply(chain, i % 7); i += 1; }
        sum
    }
    @inline("never") fn sink(depth: int) -> int {
        if depth <= 0 {
            const first = loops(6000);
            io::println(first)!!;
            var i = 0;
            var sum = 0;
            while i < 3000 { sum += chain(i % 40); i += 1; }
            io::println(sum)!!;
            chain(45)
        } else {
            sink(depth - 1) + 0
        }
    }
    fn main() { io::println(sink(20))!!; }
"#;

#[test]
fn the_jit_and_the_vm_agree_at_every_frame_limit() {
    let program = compile(NEAR_THE_LIMIT);
    let profile = profile_path("sweep");
    let mut reached = std::collections::BTreeSet::new();
    for limit in 0..=75 {
        let vm = run(&program, false, None, Some(Some(limit)));
        for jit_profile in [None, Some(profile.as_path())] {
            let jit = run(&program, true, jit_profile, Some(Some(limit)));
            assert_eq!(jit, vm, "limit={limit}");
        }
        reached.insert((vm.error.is_some(), vm.output.lines().count()));
    }
    // Failures before, between and after the loops, and success.
    assert_eq!(
        reached.into_iter().collect::<Vec<_>>(),
        [(false, 3), (true, 0), (true, 1), (true, 2)]
    );
    assert!(profile.exists(), "the sweep must run compiled loops");
}

#[test]
fn calls_that_a_compiled_loop_hands_to_the_vm_count_the_frames_below() {
    // `note` may print, so a compiled loop cannot call it natively. Its only
    // deep calls happen while the freshly compiled loop is being measured.
    let program = compile(
        r#"
        use io;
        @inline("never") fn note(n: int) -> int {
            if n <= 0 {
                if n < 0 { io::println(n)!!; }
                1
            } else {
                note(n - 1) + 1
            }
        }
        @inline("never") fn late(count: int) -> int {
            var i = 0;
            var sum = 0;
            while i < count {
                sum += note(if i >= 900 && i < 950 { 30 } else { 2 });
                i += 1;
            }
            sum
        }
        @inline("never") fn sink(depth: int) -> int {
            if depth <= 0 { late(2000) } else { sink(depth - 1) + 0 }
        }
        fn main() { io::println(sink(20))!!; }
        "#,
    );
    let mut failures = 0;
    for limit in 40..=60 {
        let vm = run(&program, false, None, Some(Some(limit)));
        // A fresh profile makes every run compile and measure the loop again.
        let profile = profile_path("bridge");
        let jit = run(&program, true, Some(&profile), Some(Some(limit)));
        assert_eq!(jit, vm, "limit={limit}");
        failures += usize::from(vm.error.is_some());
    }
    // `main`, 21 frames of `sink`, `late` and 31 frames of `note`.
    assert_eq!(failures, 54 - 40);
}

#[test]
fn a_frame_limit_keeps_the_jit_enabled() {
    let program = compile(
        r#"
        use io;
        @inline("never") fn step(n: int) -> int { n + 1 }
        fn work(count: int) -> int {
            var i = 0;
            var sum = 0;
            while i < count { sum += step(i); i += 1; }
            sum
        }
        fn main() { io::println(work(200000))!!; }
        "#,
    );
    for (name, frames) in [("default", None), ("custom", Some(Some(50)))] {
        let profile = profile_path(name);
        let result = run(&program, true, Some(&profile), frames);
        assert_eq!(result.error, None);
        assert_eq!(result.output, "20000100000\n");
        // The profile is written once a compiled loop has been measured.
        assert!(profile.exists(), "{name}: the JIT was not used");
    }
    // Every other limit still requires the interpreter.
    let profile = profile_path("steps");
    let mut output = Vec::new();
    let mut context = RuntimeContext::new(&mut output, VmCapabilities::default());
    context.configure_jit(true, Some(&profile), false);
    context.limits.max_steps = Some(u64::MAX);
    interpreter::run_with_context(&program, &mut context).unwrap();
    assert!(!profile.exists(), "metered runs must stay in the VM");
}

#[test]
fn reaching_the_limit_fits_the_documented_thread_stack() {
    let programs: Vec<Vec<u8>> = [
        RUNAWAY,
        r#"
        use clone::Clone;
        struct N { next: N? }
        extend N with Clone;
        fn main() { var a = N(nil); a.next = a; const copy = a.clone(); }
        "#,
        // A hot compiled loop of recursive calls, then a runaway recursion.
        r#"
        @inline("never") fn chain(n: int) -> int {
            if n <= 0 { 1 } else { chain(n - 1) + 1 }
        }
        fn main() {
            var i = 0;
            var sum = 0;
            while i < 20000 { sum += chain(i % 40); i += 1; }
            sum += chain(1000000);
        }
        "#,
    ]
    .iter()
    .map(|source| bytecode::encode(&compile(source)).unwrap())
    .collect();
    // The size docs/JIT_DESIGN.md asks of a thread that enables the JIT.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            for bytes in programs {
                let program = bytecode::decode(&bytes).unwrap();
                for jit in [false, true] {
                    assert_frame_limit(&run(&program, jit, None, None));
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_cyclic_derived_clone_ends_at_the_default_limit() {
    let program = compile(
        r#"
        use io;
        use clone::Clone;
        struct N { next: N? }
        extend N with Clone;
        fn main() {
            var a = N(nil);
            a.next = a;
            io::println("start")!!;
            const copy = a.clone();
        }
        "#,
    );
    for jit in [false, true] {
        let result = run(&program, jit, None, None);
        assert_frame_limit(&result);
        assert_eq!(result.output, "start\n");
    }
}

#[test]
fn an_overflowing_task_returns_the_limit_error_to_its_awaiter() {
    let program = compile(
        r#"
        use io;
        use err::Error;
        fn dive(n: int) -> int { if n == 0 { 0 } else { dive(n - 1) + 1 } }
        @async fn work(n: int) -> int { dive(n) }
        @async fn main() -> nil {
            // Each task has its own frames: both fit below the limit.
            const first = work(9000);
            const second = work(9000);
            io::println((await first!!) + (await second!!))!!;
            when await work(20000) is Error::ResourceLimit {
                io::println("limit")!!;
            }
        }
        "#,
    );
    for jit in [false, true] {
        let result = run(&program, jit, None, None);
        assert_eq!(result.error, None, "jit={jit}");
        assert_eq!(result.output, "18000\nlimit\n");
    }
}

#[test]
fn embedders_can_raise_or_remove_the_frame_limit() {
    let program = compile(
        r#"
        use io;
        @inline("never") fn descend(n: int) -> int {
            if n == 0 { 0 } else { descend(n - 1) + 1 }
        }
        fn main() { io::println(descend(30000))!!; }
        "#,
    );
    for jit in [false, true] {
        assert_frame_limit(&run(&program, jit, None, None));
        for frames in [None, Some(40_000)] {
            let result = run(&program, jit, None, Some(frames));
            assert_eq!(result.error, None);
            assert_eq!(result.output, "30000\n");
        }
        assert_frame_limit(&run(&program, jit, None, Some(Some(20_000))));
    }

    let engine = sdk::Engine::new();
    let program = engine.decode(&bytecode::encode(&program).unwrap()).unwrap();
    for jit in [false, true] {
        let limits = sdk::Limits {
            max_call_frames: None,
            ..sdk::Limits::default()
        };
        let mut output = Vec::new();
        program
            .run_in(
                &mut sdk::RunContext::new(&mut output)
                    .with_jit(jit)
                    .with_limits(limits),
            )
            .unwrap();
        assert_eq!(output, b"30000\n");
    }
}
