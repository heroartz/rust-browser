//! Automated ECMAScript Test262 Runner (`test262_runner`):
//! - Parses standard Test262 YAML frontmatter (`/*--- ... ---*/`: `negative`, `flags`, `includes`)
//! - Injects a compliant Test262 assertion harness (`Test262Error`, `assert`, `assert.sameValue`,
//!   `assert.notSameValue`, `assert.throws`, `$DONE`)
//! - Supports scanning any external Test262 directory on disk AND ships a built-in core
//!   ECMAScript regression suite executed during `cargo test`.

use crate::ConformanceSummary;
use std::path::{Path, PathBuf};
use velo_js::{JsRuntime, VmError};

/// Minimal Test262 harness prelude compatible with official Test262 tests.
const TEST262_HARNESS: &str = r#"
function Test262Error(message) {
    this.name = "Test262Error";
    this.message = message || "";
}
function assert(mustBeTrue, message) {
    if (mustBeTrue === true) return;
    throw new Test262Error(message || "Expected true but got " + mustBeTrue);
}
assert.sameValue = function(actual, expected, message) {
    let same = actual === expected ? (actual !== 0 || 1 / actual === 1 / expected) : (actual !== actual && expected !== expected);
    if (!same) {
        throw new Test262Error(message || ("Expected " + expected + " but got " + actual));
    }
};
assert.notSameValue = function(actual, unexpected, message) {
    let same = actual === unexpected ? (actual !== 0 || 1 / actual === 1 / unexpected) : (actual !== actual && unexpected !== unexpected);
    if (same) {
        throw new Test262Error(message || ("Expected value not equal to " + unexpected));
    }
};
assert.throws = function(expectedErrorCtor, func, message) {
    let threw = false;
    try {
        func();
    } catch (e) {
        if (e == null || e.constructor !== expectedErrorCtor) throw new Test262Error("Wrong exception type");
        threw = true;
    }
    if (!threw) {
        throw new Test262Error(message || "Expected function to throw");
    }
};
var __velo_done_called = false;
var __velo_done_error = null;
function $DONE(err) {
    __velo_done_called = true;
    if (err) {
        __velo_done_error = String(err);
    }
}
"#;

/// Parsed Test262 frontmatter metadata (`/*--- ... ---*/`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Test262Metadata {
    pub negative_phase: Option<String>,
    pub negative_type: Option<String>,
    pub is_async: bool,
    pub is_module: bool,
    pub only_strict: bool,
    pub includes: Vec<String>,
}

/// Parses Test262 `/*--- ... ---*/` frontmatter headers without external YAML crate bloat.
#[must_use]
pub fn parse_test262_frontmatter(source: &str) -> Test262Metadata {
    let mut meta = Test262Metadata::default();
    let Some(start) = source.find("/*---") else {
        return meta;
    };
    let rest = &source[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return meta;
    };
    let yaml = &rest[..end];
    let mut in_negative = false;

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') {
            in_negative = trimmed.starts_with("negative:");
        }
        if in_negative {
            if let Some(val) = trimmed.strip_prefix("phase:") {
                meta.negative_phase = Some(val.trim().to_owned());
            } else if let Some(val) = trimmed.strip_prefix("type:") {
                meta.negative_type = Some(val.trim().to_owned());
            }
        }
        if let Some(list) = trimmed.strip_prefix("includes:") {
            meta.includes.extend(
                list.trim()
                    .trim_matches(['[', ']'])
                    .split(',')
                    .map(|item| item.trim().trim_matches(['\'', '"']))
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        }
        if let Some(flags_str) = trimmed.strip_prefix("flags:") {
            let lower = flags_str.to_ascii_lowercase();
            if lower.contains("async") {
                meta.is_async = true;
            }
            if lower.contains("module") {
                meta.is_module = true;
            }
            if lower.contains("onlystrict") {
                meta.only_strict = true;
            }
        }
    }
    meta
}

/// Outcome of executing one Test262 case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test262CaseResult {
    Passed,
    Failed(String),
    Pending(String),
}

/// Executes a single Test262 source file in a fresh `velo-js` `JsRuntime`.
#[must_use]
pub fn run_test262_case(source: &str) -> Test262CaseResult {
    run_case(source, None)
}

fn run_case(source: &str, harness: Option<&Path>) -> Test262CaseResult {
    let meta = parse_test262_frontmatter(source);
    if meta.is_module {
        return Test262CaseResult::Pending(String::from(
            "standalone module test requires multi-file module fixture resolver",
        ));
    }

    let mut js = JsRuntime::new();
    if let Err(err) = js.eval_script(TEST262_HARNESS) {
        return Test262CaseResult::Failed(format!("harness init failed: {err}"));
    }

    for name in &meta.includes {
        let Some(dir) = harness else {
            return Test262CaseResult::Pending(format!("missing harness for {name}"));
        };
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return Test262CaseResult::Failed(format!("invalid include {name}"));
        }
        let Ok(helper) = std::fs::read_to_string(dir.join(name)) else {
            return Test262CaseResult::Pending(format!("missing include {name}"));
        };
        if let Err(err) = js.eval_script(&helper) {
            return Test262CaseResult::Failed(format!("{name}: {err}"));
        }
    }
    let body = if meta.only_strict {
        format!("\"use strict\";\n{source}")
    } else {
        source.to_owned()
    };

    let exec_res = js.eval_script(&body).and_then(|_| {
        js.run_event_loop_until_idle(64)?;
        Ok(())
    });

    match (meta.negative_phase.as_deref(), exec_res) {
        (Some(phase), Err(err)) => {
            let (actual_phase, kind) = match &err {
                VmError::Parse(_) | VmError::Compile(_) => ("parse", "SyntaxError"),
                VmError::TypeError(_) => ("runtime", "TypeError"),
                VmError::ReferenceError(_) => ("runtime", "ReferenceError"),
                VmError::RangeError(_) => ("runtime", "RangeError"),
                VmError::SyntaxError(_) => ("runtime", "SyntaxError"),
                _ => ("unknown", "unknown"),
            };
            if (phase == actual_phase || (phase == "early" && actual_phase == "parse"))
                && meta.negative_type.as_deref() == Some(kind)
            {
                Test262CaseResult::Passed
            } else {
                Test262CaseResult::Failed(format!(
                    "expected {phase} {:?}, got {err}",
                    meta.negative_type
                ))
            }
        }
        (Some(phase), Ok(())) => {
            Test262CaseResult::Failed(format!("expected negative `{phase}` error, but passed"))
        }
        (None, Err(err)) => Test262CaseResult::Failed(err.to_string()),
        (None, Ok(())) => {
            if meta.is_async {
                let done_called = js
                    .eval_script("__velo_done_called")
                    .ok()
                    .map(|v| js.format_val(v));
                let done_err = js
                    .eval_script("__velo_done_error")
                    .ok()
                    .map(|v| js.format_val(v));
                if done_called.as_deref() != Some("true") {
                    return Test262CaseResult::Failed(String::from(
                        "async test did not call $DONE",
                    ));
                }
                if let Some(err_s) = done_err
                    && err_s != "null"
                {
                    return Test262CaseResult::Failed(format!("$DONE failed: {err_s}"));
                }
            }
            Test262CaseResult::Passed
        }
    }
}

/// Recursively scans an external Test262 directory (`test/`) and executes up to `max_cases` `.js` files.
#[must_use]
pub fn run_external_test262_dir(root: &Path, max_cases: Option<usize>) -> ConformanceSummary {
    let mut files = Vec::new();
    let mut failures = Vec::new();
    let harness = root
        .ancestors()
        .map(|p| p.join("harness"))
        .find(|p| p.is_dir());
    let test = root.join("test");
    collect_js_files(
        if test.is_dir() { &test } else { root },
        &mut files,
        &mut failures,
    );
    files.sort();
    if let Some(limit) = max_cases {
        files.truncate(limit);
    }

    let mut passed = 0usize;
    let mut pending = 0usize;
    for path in files {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                failures.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        match run_case(&src, harness.as_deref()) {
            Test262CaseResult::Passed => passed += 1,
            Test262CaseResult::Pending(_) => pending += 1,
            Test262CaseResult::Failed(msg) => {
                failures.push(format!("{}: {msg}", path.display()));
            }
        }
    }

    ConformanceSummary {
        suite: format!("test262-external({})", root.display()),
        passed,
        failed: failures.len(),
        pending,
        failures,
    }
}

fn collect_js_files(dir: &Path, out: &mut Vec<PathBuf>, failures: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            failures.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    for result in entries {
        let (path, kind) = match result.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
            Ok(pair) => pair,
            Err(e) => {
                failures.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        if kind.is_dir() {
            collect_js_files(&path, out, failures);
        } else if kind.is_file()
            && path.extension().and_then(|e| e.to_str()) == Some("js")
            && !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_FIXTURE.js"))
        {
            out.push(path);
        }
    }
}

/// Executes the built-in curated Test262-format ECMAScript conformance subset.
#[must_use]
pub fn run_test262_subset() -> ConformanceSummary {
    let cases: &[(&str, &str)] = &[
        (
            "language/expressions/addition/basic",
            r#"/*---
description: numeric addition and string concatenation
---*/
assert.sameValue(1 + 2 * 3, 7);
assert.sameValue("velo" + "-" + 2, "velo-2");"#,
        ),
        (
            "language/statements/let-const/block-scope",
            r"/*---
description: let and const block scoping
---*/
let x = 10;
{ let x = 20; assert.sameValue(x, 20); }
assert.sameValue(x, 10);",
        ),
        (
            "language/expressions/arrow-function/lexical-this",
            r#"/*---
description: arrow function preserves lexical this and mutable closures
---*/
const obj = {
    factor: 3,
    scale(list) { return list.map(n => n * this.factor); }
};
const res = obj.scale([2, 4, 6]);
assert.sameValue(res.join(","), "6,12,18");"#,
        ),
        (
            "language/expressions/destructuring/rest-spread",
            r#"/*---
description: array/object destructuring, default params, rest, spread
---*/
const [first, ...rest] = [1, 2, 3, 4];
const { a, b = 99 } = { a: 42 };
const merged = [first, ...rest, a, b];
assert.sameValue(merged.join(","), "1,2,3,4,42,99");"#,
        ),
        (
            "language/statements/class/extends-super",
            r#"/*---
description: ES6 class inheritance and super calls
---*/
class Animal {
    constructor(name) { this.name = name; }
    speak() { return this.name; }
}
class Dog extends Animal {
    speak() { return super.speak() + ":woof"; }
}
assert.sameValue(new Dog("Rex").speak(), "Rex:woof");"#,
        ),
        (
            "language/expressions/optional-chaining-nullish",
            r"/*---
description: optional chaining and nullish coalescing
---*/
const cfg = { nested: { port: 0 } };
assert.sameValue(cfg.nested?.port ?? 8080, 0);
assert.sameValue(cfg.missing?.port ?? 8080, 8080);",
        ),
        (
            "language/statements/try/finally-unwind",
            r#"/*---
description: try/catch/finally execution ordering
---*/
let trace = [];
try {
    trace.push("try");
    throw new Error("boom");
} catch (e) {
    trace.push("catch:" + e.message);
} finally {
    trace.push("finally");
}
assert.sameValue(trace.join("|"), "try|catch:boom|finally");"#,
        ),
        (
            "built-ins/Promise/async-await-microtask-order",
            r#"/*---
description: Promise and async/await microtask ordering
flags: [async]
---*/
(async function() {
    const out = [];
    out.push("1");
    Promise.resolve().then(() => out.push("2"));
    const v = await Promise.resolve("3");
    out.push(v);
    assert.sameValue(out.join(","), "1,2,3");
    $DONE();
})();"#,
        ),
        (
            "built-ins/Proxy/get-set-reflect",
            r"/*---
description: Proxy traps with Reflect forwarding
---*/
const target = { count: 1 };
const p = new Proxy(target, {
    get(t, k) { return Reflect.get(t, k) * 10; }
});
assert.sameValue(p.count, 10);",
        ),
        (
            "built-ins/Symbol/iterator-for-of",
            r"/*---
description: custom Symbol.iterator consumed by for..of
---*/
const range = {
    [Symbol.iterator]() {
        let cur = 1;
        return {
            next() {
                if (cur <= 3) return { value: cur++, done: false };
                return { value: undefined, done: true };
            }
        };
    }
};
let sum = 0;
for (const n of range) sum += n;
assert.sameValue(sum, 6);",
        ),
        (
            "built-ins/Map-Set/operations",
            r#"/*---
description: Map and Set size/get/has/delete
---*/
const m = new Map([["a", 1], ["b", 2]]);
m.set("c", 3);
assert.sameValue(m.size, 3);
assert.sameValue(m.get("b"), 2);
const s = new Set([1, 2, 2, 3]);
assert.sameValue(s.size, 3);"#,
        ),
        (
            "built-ins/TypedArray/clamped-float32-uint16",
            r"/*---
description: Uint8ClampedArray, Uint16Array, Float32Array views
---*/
const clamped = new Uint8ClampedArray(3);
clamped[0] = -10;
clamped[1] = 128;
clamped[2] = 999;
assert.sameValue(clamped[0], 0);
assert.sameValue(clamped[1], 128);
assert.sameValue(clamped[2], 255);
const f32 = new Float32Array([1.5, -2.25]);
assert.sameValue(f32[0], 1.5);
assert.sameValue(f32[1], -2.25);
const u16 = new Uint16Array([65535]);
assert.sameValue(u16[0], 65535);",
        ),
        (
            "built-ins/JSON/parse-stringify",
            r#"/*---
description: JSON roundtrip serialization
---*/
const obj = JSON.parse('{"k":[1,true,"velo"]}');
assert.sameValue(obj.k[2], "velo");
assert.sameValue(JSON.stringify(obj), '{"k":[1,true,"velo"]}');"#,
        ),
        (
            "built-ins/RegExp/exec-replace",
            r#"/*---
description: RegExp test and exec
---*/
const re = /velo-([0-9]+)/i;
assert.sameValue(re.test("VELO-42"), true);
const m = re.exec("VELO-42");
assert.sameValue(m[1], "42");"#,
        ),
        (
            "language/negative/syntax-error",
            r"/*---
description: invalid syntax must fail at parse phase
negative:
  phase: parse
  type: SyntaxError
---*/
let = 123;",
        ),
        (
            "language/negative/runtime-throw",
            r"/*---
description: uncaught TypeError fails at runtime
negative:
  phase: runtime
  type: TypeError
---*/
const x = null;
x.prop;",
        ),
    ];

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut pending = 0usize;
    let mut failures = Vec::new();

    for &(name, src) in cases {
        match run_test262_case(src) {
            Test262CaseResult::Passed => passed += 1,
            Test262CaseResult::Pending(_) => pending += 1,
            Test262CaseResult::Failed(msg) => {
                failed += 1;
                failures.push(format!("{name}: {msg}"));
            }
        }
    }

    ConformanceSummary {
        suite: String::from("test262-core-subset"),
        passed,
        failed,
        pending,
        failures,
    }
}
