//! Compact WPT testharness subset for trusted local fixtures.
use crate::{ConformanceSummary, compare_framebuffers, render_html_to_framebuffer};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::Duration,
};
use velo_dom::parse_html;
use velo_js::JsRuntime;
use velo_webapi::{WebApiConfig, helpers::get_prop_val, install_web_apis_on_runtime};

const HARNESS: &str = r#"
var count=0, pending=0, failed=false;
function assert_true(x){if(x!==true) throw new Error("expected true");}
function assert_false(x){assert_true(x===false);}
function assert_equals(x,y){if(x!==y) throw new Error("not equal");}
function assert_not_equals(x,y){assert_true(x!==y);}
function test(f){count++;f();}
function promise_test(f){count++;pending++;f().then(()=>{pending--;},()=>{failed=true;pending--;});}
"#;

fn execute(html: &str, source: &str, url: &str) -> Result<bool, String> {
    let mut js = JsRuntime::new();
    js.attach_dom(parse_html(html).document);
    let handle = install_web_apis_on_runtime(&mut js, WebApiConfig::for_url(url))
        .map_err(|e| e.to_string())?;
    js.eval_script(HARNESS)
        .and_then(|_| js.eval_script(source))
        .map_err(|e| e.to_string())?;
    let done = handle
        .pump_until(js.vm_mut(), Duration::from_secs(3), |vm| {
            get_prop_val(vm, vm.global, "pending").and_then(velo_js::JsVal::as_number) == Some(0.0)
        })
        .map_err(|e| e.to_string())?;
    if !done {
        return Err("timeout".into());
    }
    let result = js
        .eval_script("failed ? 'failed' : (count > 0 ? 'pass' : 'skip')")
        .map_err(|e| e.to_string())?;
    match js.format_val(result).as_str() {
        "pass" => Ok(true),
        "skip" => Ok(false),
        _ => Err("promise_test failed".into()),
    }
}

fn record(report: &mut ConformanceSummary, name: &str, outcome: Result<bool, String>) {
    match outcome {
        Ok(true) => report.passed += 1,
        Ok(false) => report.pending += 1,
        Err(e) => {
            report.failed += 1;
            report.failures.push(format!("{name}: {e}"));
        }
    }
}
fn external(path: &Path) -> Result<bool, String> {
    let src = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let url = "https://web-platform.test/";
    if path.extension().is_some_and(|e| e == "js") {
        if src.contains("META: script=") {
            return Ok(false);
        }
        return execute("", &src, url);
    }
    let doc = parse_html(&src).document;
    let mut body = String::new();
    for id in doc.find_all_tags(doc.root, "script") {
        if let Some(name) = doc.get_attribute(id, "src") {
            if !matches!(
                name,
                "/resources/testharness.js" | "/resources/testharnessreport.js"
            ) {
                return Ok(false);
            }
        } else {
            body.push_str(&doc.text_content(id));
            body.push('\n');
        }
    }
    if !src.contains("testharness.js") || body.contains("async_test(") {
        return Ok(false);
    }
    execute(&src, &body, url)
}
fn scan(dir: &Path, r: &mut ConformanceSummary) -> std::io::Result<()> {
    let mut paths = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    paths.sort_by_key(std::fs::DirEntry::file_name);
    for entry in paths {
        let path = entry.path();
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if kind.is_dir() && !matches!(&*name, "resources" | "support" | ".git") {
            scan(&path, r)?;
        } else if kind.is_file()
            && [".html", ".htm", ".any.js", ".window.js"]
                .iter()
                .any(|ext| name.ends_with(ext))
        {
            record(r, &path.display().to_string(), external(&path));
        }
    }
    Ok(())
}

#[must_use]
pub fn run_external_wpt_dir(dir: &Path) -> ConformanceSummary {
    let mut r = ConformanceSummary {
        suite: "external-wpt".into(),
        passed: 0,
        failed: 0,
        pending: 0,
        failures: vec![],
    };
    if let Err(e) = scan(dir, &mut r) {
        record(&mut r, &dir.display().to_string(), Err(e.to_string()));
    }
    r
}

fn fetch_fixture() -> Result<bool, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!(
        "http://{}/",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let server = std::thread::spawn(move || {
        for _ in 0..400 {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                if matches!(stream.read(&mut [0;4096]),Ok(n) if n>0) {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nvelo",
                    );
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let outcome = execute(
        "",
        r#"promise_test(async function(){
 const resp=await fetch("/text"); assert_equals(resp.status,200);
 const reader=resp.body.getReader();const part=await reader.read();
 const decoder = new TextDecoder(); assert_equals(decoder.decode(part.value),"velo");const end=await reader.read();assert_true(end.done);
 });"#,
        &url,
    );
    server.join().map_err(|_| "server failed")?;
    outcome
}
#[must_use]
pub fn run_wpt_suite() -> ConformanceSummary {
    let mut r = ConformanceSummary {
        suite: "local-wpt".into(),
        passed: 0,
        failed: 0,
        pending: 0,
        failures: vec![],
    };
    for (name, html, src) in [
        (
            "html",
            "<ul><li>a<li>b</ul>",
            r#"test(()=>assert_equals(document.querySelectorAll("li").length,2));"#,
        ),
        (
            "shadow",
            "<div id='host'></div>",
            r#"test(()=>{const h=document.getElementById("host");const s=h.attachShadow({mode:"open"});assert_equals(h.shadowRoot,s);});"#,
        ),
        (
            "url",
            "",
            r#"test(()=>assert_equals(new URL("https://example.org/a?x=1").pathname,"/a"));"#,
        ),
        (
            "storage",
            "",
            r#"test(()=>{localStorage.setItem("item","v");assert_equals(localStorage.getItem("item"),"v");localStorage.removeItem("item");});"#,
        ),
    ] {
        record(
            &mut r,
            name,
            execute(html, src, "https://web-platform.test/"),
        );
    }
    for (name, layout) in [
        ("cascade", ""),
        ("flex", "display:flex;"),
        ("grid", "display:grid;grid-template-columns:4px 4px;"),
    ] {
        let css = format!(
            "body{{margin:0}} #box{{{layout}width:8px}} #first{{background-color:#ff0000}} div{{background-color:#0000ff;height:4px;width:4px}}"
        );
        let fb = render_html_to_framebuffer(
            "<div id='box'><div id='first'></div><div></div></div>",
            &css,
            8,
            4,
        );
        let mut row = [255, 0, 0, 255].repeat(4);
        row.extend([0, 0, 255, 255].repeat(4));
        record(
            &mut r,
            name,
            if compare_framebuffers(name, &fb, &row.repeat(4), 0, 0).passed {
                Ok(true)
            } else {
                Err("render mismatch".into())
            },
        );
    }
    record(&mut r, "fetch-streams", fetch_fixture());
    r
}
#[test]
fn local_wpt() {
    let r = run_wpt_suite();
    assert_eq!(r.passed, 8, "{r:?}");
}
#[test]
fn external_wpt() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("velo-wpt-{}", std::process::id()));
    fs::create_dir_all(dir.join("html"))?;
    fs::write(
        dir.join("html/a.html"),
        "<script src='/resources/testharness.js'></script><script>test(()=>assert_true(true));</script>",
    )?;
    fs::write(dir.join("b.any.js"), "test(()=>assert_equals(1,2));")?;
    fs::write(dir.join("c.html"), "<div></div>")?;
    let result = run_external_wpt_dir(&dir);
    fs::remove_dir_all(dir)?;
    assert_eq!(
        (result.passed, result.failed, result.pending),
        (1, 1, 1),
        "{result:?}"
    );
    Ok(())
}
