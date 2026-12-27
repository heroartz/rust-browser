//! Navigation, Environment, and High-Resolution Timing APIs:
//! `location`, `history` (`pushState`/`replaceState`/`back`/`forward`/`go` + `popstate`),
//! `navigator`, `matchMedia` (backed by `velo-style`), and `performance` (`now`/`mark`/`measure`).

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    attach_event_target_methods, def_host_fn, def_native, fire_target_event, set_prop_str,
    set_prop_val, structured_clone_val,
};
use crate::streams_fetch::populate_url_props;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use velo_js::event_loop::{new_pending_promise, resolve_promise};
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_net::ParsedUrl;
use velo_style::{MediaContext, evaluate_media_query};

struct HistoryEntry {
    state: JsVal,
    url: String,
}

struct HistoryState {
    entries: Vec<HistoryEntry>,
    index: usize,
}

#[derive(Clone)]
struct PerfEntry {
    name: String,
    entry_type: &'static str,
    start_time: f64,
    duration: f64,
}

/// Installs `window` alias, `location`, `history`, `navigator`, `matchMedia`, and `performance`.
pub fn install_navigation_and_timing(
    vm: &mut Vm,
    current_url: &Rc<RefCell<String>>,
    media: Rc<RefCell<MediaContext>>,
) {
    // Ensure `window` and `self` alias global, and global has EventTarget methods for `popstate`.
    let g = vm.global;
    def_native(vm, g, "encodeURIComponent", |vm, _, args| {
        use std::fmt::Write as _;
        let text = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
        let mut encoded = String::new();
        for b in text.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                encoded.push(char::from(b));
            } else {
                let _ = write!(encoded, "%{b:02X}");
            }
        }
        Ok(JsVal::from_str(vm.heap.strings.intern(&encoded)))
    });
    set_prop_val(vm, g, "window", JsVal::from_obj(g));
    set_prop_val(vm, g, "self", JsVal::from_obj(g));
    if crate::helpers::get_prop_val(vm, g, "addEventListener").is_none() {
        attach_event_target_methods(vm, g);
    }

    // location
    let loc_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    sync_location(vm, loc_obj, &current_url.borrow());
    def_native(vm, loc_obj, "toString", |vm, this, _args| {
        let href = this
            .as_obj()
            .and_then(|o| crate::helpers::get_prop_str(vm, o, "href"))
            .unwrap_or_default();
        Ok(JsVal::from_str(vm.heap.strings.intern(&href)))
    });
    set_prop_val(vm, vm.global, "location", JsVal::from_obj(loc_obj));

    // history
    let initial_url = current_url.borrow().clone();
    let hist_state = Rc::new(RefCell::new(HistoryState {
        entries: vec![HistoryEntry {
            state: JsVal::NULL,
            url: initial_url,
        }],
        index: 0,
    }));
    let hist_gc = Rc::clone(&hist_state);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        for e in &hist_gc.borrow().entries {
            if let Some(oid) = e.state.as_obj() {
                roots.push(oid);
            }
        }
    }));

    let hist_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, hist_obj, "length", JsVal::from_i32(1));
    set_prop_val(vm, hist_obj, "state", JsVal::NULL);

    let hs = Rc::clone(&hist_state);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        hist_obj,
        "pushState",
        vec![hist_obj, loc_obj],
        Rc::new(move |vm, _this, args| {
            let raw_state = args.first().copied().unwrap_or(JsVal::NULL);
            let cloned = structured_clone_val(vm, raw_state)?;
            let new_url = resolve_history_url(
                &cu.borrow(),
                args.get(2)
                    .copied()
                    .filter(|v| !v.is_nullish())
                    .map(|v| vm.to_string(v)),
            )?;
            let mut st = hs.borrow_mut();
            let trunc_len = st.index + 1;
            st.entries.truncate(trunc_len);
            st.entries.push(HistoryEntry {
                state: cloned,
                url: new_url.clone(),
            });
            st.index = st.entries.len() - 1;
            let len = st.entries.len() as i32;
            drop(st);

            (*cu.borrow_mut()).clone_from(&new_url);
            sync_location(vm, loc_obj, &new_url);
            set_prop_val(vm, hist_obj, "length", JsVal::from_i32(len));
            set_prop_val(vm, hist_obj, "state", cloned);
            Ok(JsVal::UNDEFINED)
        }),
    );

    let hs = Rc::clone(&hist_state);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        hist_obj,
        "replaceState",
        vec![hist_obj, loc_obj],
        Rc::new(move |vm, _this, args| {
            let raw_state = args.first().copied().unwrap_or(JsVal::NULL);
            let cloned = structured_clone_val(vm, raw_state)?;
            let new_url = resolve_history_url(
                &cu.borrow(),
                args.get(2)
                    .copied()
                    .filter(|v| !v.is_nullish())
                    .map(|v| vm.to_string(v)),
            )?;
            let mut st = hs.borrow_mut();
            let idx = st.index;
            if let Some(entry) = st.entries.get_mut(idx) {
                entry.state = cloned;
                entry.url.clone_from(&new_url);
            }
            drop(st);

            (*cu.borrow_mut()).clone_from(&new_url);
            sync_location(vm, loc_obj, &new_url);
            set_prop_val(vm, hist_obj, "state", cloned);
            Ok(JsVal::UNDEFINED)
        }),
    );

    let hs = Rc::clone(&hist_state);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        hist_obj,
        "go",
        vec![hist_obj, loc_obj],
        Rc::new(move |vm, _this, args| {
            let delta = args
                .first()
                .copied()
                .map_or(0_i32, |v| vm.to_number(v) as i32);
            traverse_history(vm, &hs, &cu, hist_obj, loc_obj, delta)
        }),
    );

    let hs = Rc::clone(&hist_state);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        hist_obj,
        "back",
        vec![hist_obj, loc_obj],
        Rc::new(move |vm, _this, _args| traverse_history(vm, &hs, &cu, hist_obj, loc_obj, -1)),
    );

    let hs = Rc::clone(&hist_state);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        hist_obj,
        "forward",
        vec![hist_obj, loc_obj],
        Rc::new(move |vm, _this, _args| traverse_history(vm, &hs, &cu, hist_obj, loc_obj, 1)),
    );

    set_prop_val(vm, vm.global, "history", JsVal::from_obj(hist_obj));

    // navigator
    let nav_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(
        vm,
        nav_obj,
        "userAgent",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Velo/2.0",
    );
    set_prop_str(vm, nav_obj, "language", "en-US");
    let en_us = JsVal::from_str(vm.heap.strings.intern("en-US"));
    let langs = vm.heap.alloc_array(Some(vm.array_proto), vec![en_us]);
    set_prop_val(vm, nav_obj, "languages", JsVal::from_obj(langs));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get() as i32);
    set_prop_val(vm, nav_obj, "hardwareConcurrency", JsVal::from_i32(cores));
    set_prop_val(vm, nav_obj, "onLine", JsVal::TRUE);
    set_prop_str(vm, nav_obj, "platform", "Win32");
    set_prop_str(vm, nav_obj, "vendor", "Velo");

    let clip_buf = Rc::new(RefCell::new(String::new()));
    let clip_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    let cb = Rc::clone(&clip_buf);
    def_host_fn(
        vm,
        clip_obj,
        "writeText",
        vec![],
        Rc::new(move |vm, _this, args| {
            *cb.borrow_mut() = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let p = new_pending_promise(vm);
            resolve_promise(vm, p, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(p))
        }),
    );
    let cb = Rc::clone(&clip_buf);
    def_host_fn(
        vm,
        clip_obj,
        "readText",
        vec![],
        Rc::new(move |vm, _this, _args| {
            let p = new_pending_promise(vm);
            let s = cb.borrow().clone();
            let val = JsVal::from_str(vm.heap.strings.intern(&s));
            resolve_promise(vm, p, val);
            Ok(JsVal::from_obj(p))
        }),
    );
    set_prop_val(vm, nav_obj, "clipboard", JsVal::from_obj(clip_obj));
    set_prop_val(vm, vm.global, "navigator", JsVal::from_obj(nav_obj));

    // matchMedia(query)
    let mql_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, mql_proto);
    def_host_fn(
        vm,
        vm.global,
        "matchMedia",
        vec![mql_proto],
        Rc::new(move |vm, _this, args| {
            let query = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let matched = evaluate_media_query(&query, *media.borrow());
            let obj = vm.heap.alloc_plain(Some(mql_proto));
            set_prop_str(vm, obj, "media", &query);
            set_prop_val(vm, obj, "matches", JsVal::from_bool(matched));
            Ok(JsVal::from_obj(obj))
        }),
    );

    // performance
    let origin_time = Instant::now();
    let entries: Rc<RefCell<Vec<PerfEntry>>> = Rc::new(RefCell::new(Vec::new()));
    let perf_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    let time_origin = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    set_prop_val(vm, perf_obj, "timeOrigin", JsVal::from_f64(time_origin));

    def_host_fn(
        vm,
        perf_obj,
        "now",
        vec![],
        Rc::new(move |_vm, _this, _args| {
            Ok(JsVal::from_f64(
                origin_time.elapsed().as_secs_f64() * 1000.0,
            ))
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "mark",
        vec![],
        Rc::new(move |vm, _this, args| {
            let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let now = origin_time.elapsed().as_secs_f64() * 1000.0;
            let entry = PerfEntry {
                name,
                entry_type: "mark",
                start_time: now,
                duration: 0.0,
            };
            ent.borrow_mut().push(entry.clone());
            Ok(JsVal::from_obj(perf_entry_to_js(vm, &entry)))
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "measure",
        vec![],
        Rc::new(move |vm, _this, args| {
            let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let now = origin_time.elapsed().as_secs_f64() * 1000.0;
            let start_mark = args
                .get(1)
                .copied()
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v));
            let end_mark = args
                .get(2)
                .copied()
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v));

            let list = ent.borrow();
            let start_time = start_mark
                .as_deref()
                .and_then(|n| {
                    list.iter()
                        .rev()
                        .find(|e| e.name == n)
                        .map(|e| e.start_time)
                })
                .unwrap_or(0.0);
            let end_time = end_mark
                .as_deref()
                .and_then(|n| {
                    list.iter()
                        .rev()
                        .find(|e| e.name == n)
                        .map(|e| e.start_time)
                })
                .unwrap_or(now);
            drop(list);

            let entry = PerfEntry {
                name,
                entry_type: "measure",
                start_time,
                duration: (end_time - start_time).max(0.0),
            };
            ent.borrow_mut().push(entry.clone());
            Ok(JsVal::from_obj(perf_entry_to_js(vm, &entry)))
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "getEntriesByName",
        vec![],
        Rc::new(move |vm, _this, args| {
            let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let matched: Vec<PerfEntry> = ent
                .borrow()
                .iter()
                .filter(|e| e.name == name)
                .cloned()
                .collect();
            let arr: Vec<JsVal> = matched
                .iter()
                .map(|e| JsVal::from_obj(perf_entry_to_js(vm, e)))
                .collect();
            Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), arr),
            ))
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "getEntriesByType",
        vec![],
        Rc::new(move |vm, _this, args| {
            let ty = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let matched: Vec<PerfEntry> = ent
                .borrow()
                .iter()
                .filter(|e| e.entry_type == ty)
                .cloned()
                .collect();
            let arr: Vec<JsVal> = matched
                .iter()
                .map(|e| JsVal::from_obj(perf_entry_to_js(vm, e)))
                .collect();
            Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), arr),
            ))
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "clearMarks",
        vec![],
        Rc::new(move |vm, _this, args| {
            let name = args
                .first()
                .copied()
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_string(v));
            ent.borrow_mut()
                .retain(|e| e.entry_type != "mark" || name.as_deref().is_some_and(|n| e.name != n));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let ent = Rc::clone(&entries);
    def_host_fn(
        vm,
        perf_obj,
        "clearMeasures",
        vec![],
        Rc::new(move |vm, _this, args| {
            let name = args
                .first()
                .copied()
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_string(v));
            ent.borrow_mut().retain(|e| {
                e.entry_type != "measure" || name.as_deref().is_some_and(|n| e.name != n)
            });
            Ok(JsVal::UNDEFINED)
        }),
    );

    set_prop_val(vm, vm.global, "performance", JsVal::from_obj(perf_obj));
}

fn perf_entry_to_js(vm: &mut Vm, entry: &PerfEntry) -> ObjId {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, obj, "name", &entry.name);
    set_prop_str(vm, obj, "entryType", entry.entry_type);
    set_prop_val(vm, obj, "startTime", JsVal::from_f64(entry.start_time));
    set_prop_val(vm, obj, "duration", JsVal::from_f64(entry.duration));
    obj
}

fn sync_location(vm: &mut Vm, loc_obj: ObjId, raw: &str) {
    if let Ok(parsed) = ParsedUrl::parse(raw) {
        populate_url_props(vm, loc_obj, &parsed, None);
    } else {
        set_prop_str(vm, loc_obj, "href", raw);
        set_prop_str(vm, loc_obj, "origin", "null");
    }
}

fn resolve_history_url(current: &str, raw: Option<String>) -> Result<String, VmError> {
    let Some(r) = raw else {
        return Ok(current.to_owned());
    };
    let cur = ParsedUrl::parse(current).map_err(|e| VmError::TypeError(e.to_string()))?;
    let next = cur
        .resolve(&r)
        .map_err(|e| VmError::TypeError(format!("Invalid history URL `{r}`: {e}")))?;
    if next.origin() != cur.origin() {
        return Err(VmError::TypeError(String::from(
            "SecurityError: history state URL must be same-origin",
        )));
    }
    Ok(next.to_string())
}

fn traverse_history(
    vm: &mut Vm,
    hs: &Rc<RefCell<HistoryState>>,
    cu: &Rc<RefCell<String>>,
    hist_obj: ObjId,
    loc_obj: ObjId,
    delta: i32,
) -> Result<JsVal, VmError> {
    if delta == 0 {
        return Ok(JsVal::UNDEFINED);
    }
    let mut st = hs.borrow_mut();
    let target = st.index as isize + delta as isize;
    if target < 0 || (target as usize) >= st.entries.len() {
        return Ok(JsVal::UNDEFINED);
    }
    st.index = target as usize;
    let state_val = st.entries[st.index].state;
    let url = st.entries[st.index].url.clone();
    drop(st);

    (*cu.borrow_mut()).clone_from(&url);
    sync_location(vm, loc_obj, &url);
    set_prop_val(vm, hist_obj, "state", state_val);

    // Queue popstate event asynchronously via microtask so synchronous code completes first.
    let global = vm.global;
    let dispatch = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "dispatchPopstate",
        state_val.as_obj().into_iter().collect(),
        Rc::new(move |vm, _this, _args| {
            let ev = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_str(vm, ev, "type", "popstate");
            set_prop_val(vm, ev, "state", state_val);
            fire_target_event(vm, global, "popstate", JsVal::from_obj(ev))?;
            Ok(JsVal::UNDEFINED)
        }),
    );
    vm.event_loop
        .enqueue_microtask(JsVal::from_obj(dispatch), Vec::new());
    Ok(JsVal::UNDEFINED)
}
