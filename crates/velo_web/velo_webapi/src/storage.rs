//! Origin-isolated Web Storage (`localStorage` / `sessionStorage`) and SQLite WAL-backed
//! **IndexedDB** (`indexedDB.open`, `onupgradeneeded`, `transaction`, `objectStore`, `index`,
//! `openCursor` + `cursor.continue()`, `IDBKeyRange`).

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    attach_event_target_methods, def_host_fn, fire_target_event, get_prop_str, get_prop_val,
    js_to_json, json_to_js, set_prop_str, set_prop_val,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use velo_js::{JsVal, ObjId, Vm, VmError};

/// SQLite WAL-backed storage engine shared by `localStorage` and `indexedDB` for one origin.
pub struct OriginStorageBackend {
    origin: String,
    conn: Connection,
    session_kv: BTreeMap<String, String>,
}

impl OriginStorageBackend {
    /// Opens a persistent SQLite WAL database at `path` (or in-memory when `path` is `None`).
    pub fn open(origin: impl Into<String>, path: Option<&Path>) -> Result<Self, rusqlite::Error> {
        let conn = match path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                Connection::open(p)?
            }
            None => Connection::open_in_memory()?,
        };
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_local_storage (
                origin TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (origin, key)
            );
            CREATE TABLE IF NOT EXISTS idb_databases (
                origin TEXT NOT NULL,
                db_name TEXT NOT NULL,
                version INTEGER NOT NULL,
                PRIMARY KEY (origin, db_name)
            );
            CREATE TABLE IF NOT EXISTS idb_stores (
                origin TEXT NOT NULL,
                db_name TEXT NOT NULL,
                store_name TEXT NOT NULL,
                key_path TEXT,
                auto_increment INTEGER NOT NULL DEFAULT 0,
                next_id INTEGER NOT NULL DEFAULT 1,
                PRIMARY KEY (origin, db_name, store_name)
            );
            CREATE TABLE IF NOT EXISTS idb_indexes (
                origin TEXT NOT NULL,
                db_name TEXT NOT NULL,
                store_name TEXT NOT NULL,
                index_name TEXT NOT NULL,
                key_path TEXT NOT NULL,
                is_unique INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (origin, db_name, store_name, index_name)
            );
            CREATE TABLE IF NOT EXISTS idb_records (
                origin TEXT NOT NULL,
                db_name TEXT NOT NULL,
                store_name TEXT NOT NULL,
                key_json TEXT NOT NULL,
                value_json TEXT NOT NULL,
                PRIMARY KEY (origin, db_name, store_name, key_json)
            );",
        )?;
        Ok(Self {
            origin: origin.into(),
            conn,
            session_kv: BTreeMap::new(),
        })
    }

    fn local_get(&self, key: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM web_local_storage WHERE origin = ?1 AND key = ?2",
                params![self.origin, key],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn local_set(&self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO web_local_storage (origin, key, value) VALUES (?1, ?2, ?3)",
            params![self.origin, key, value],
        );
    }

    fn local_remove(&self, key: &str) {
        let _ = self.conn.execute(
            "DELETE FROM web_local_storage WHERE origin = ?1 AND key = ?2",
            params![self.origin, key],
        );
    }

    fn local_clear(&self) {
        let _ = self.conn.execute(
            "DELETE FROM web_local_storage WHERE origin = ?1",
            params![self.origin],
        );
    }

    fn local_keys(&self) -> Vec<String> {
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT key FROM web_local_storage WHERE origin = ?1 ORDER BY key ASC")
        else {
            return Vec::new();
        };
        stmt.query_map(params![self.origin], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    fn idb_get_version(&self, db_name: &str) -> i64 {
        self.conn
            .query_row(
                "SELECT version FROM idb_databases WHERE origin = ?1 AND db_name = ?2",
                params![self.origin, db_name],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    fn idb_set_version(&self, db_name: &str, version: i64) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO idb_databases (origin, db_name, version) VALUES (?1, ?2, ?3)",
            params![self.origin, db_name, version],
        );
    }

    fn idb_create_store(
        &self,
        db_name: &str,
        store_name: &str,
        key_path: Option<&str>,
        auto_increment: bool,
    ) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO idb_stores (origin, db_name, store_name, key_path, auto_increment, next_id) VALUES (?1, ?2, ?3, ?4, ?5, 1)",
            params![self.origin, db_name, store_name, key_path, i32::from(auto_increment)],
        );
    }

    fn idb_delete_store(&self, db_name: &str, store_name: &str) {
        let _ = self.conn.execute(
            "DELETE FROM idb_stores WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            params![self.origin, db_name, store_name],
        );
        let _ = self.conn.execute(
            "DELETE FROM idb_indexes WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            params![self.origin, db_name, store_name],
        );
        let _ = self.conn.execute(
            "DELETE FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            params![self.origin, db_name, store_name],
        );
    }

    fn idb_store_meta(
        &self,
        db_name: &str,
        store_name: &str,
    ) -> Option<(Option<String>, bool, i64)> {
        self.conn
            .query_row(
                "SELECT key_path, auto_increment, next_id FROM idb_stores WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                params![self.origin, db_name, store_name],
                |r| Ok((r.get(0)?, r.get::<_, i32>(1)? != 0, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn idb_create_index(
        &self,
        db_name: &str,
        store_name: &str,
        index_name: &str,
        key_path: &str,
        unique: bool,
    ) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO idb_indexes (origin, db_name, store_name, index_name, key_path, is_unique) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![self.origin, db_name, store_name, index_name, key_path, i32::from(unique)],
        );
    }

    fn idb_index_meta(
        &self,
        db_name: &str,
        store_name: &str,
        index_name: &str,
    ) -> Option<(String, bool)> {
        self.conn
            .query_row(
                "SELECT key_path, is_unique FROM idb_indexes WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND index_name = ?4",
                params![self.origin, db_name, store_name, index_name],
                |r| Ok((r.get(0)?, r.get::<_, i32>(1)? != 0)),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn idb_put(
        &self,
        db_name: &str,
        store_name: &str,
        mut val: serde_json::Value,
        explicit_key: Option<serde_json::Value>,
        fail_if_exists: bool,
    ) -> Result<serde_json::Value, String> {
        let (key_path, auto_inc, next_id) = self
            .idb_store_meta(db_name, store_name)
            .ok_or_else(|| format!("NotFoundError: object store `{store_name}` not found"))?;

        let key = if let Some(k) = explicit_key {
            k
        } else if let Some(kp) = &key_path {
            if let Some(extracted) = extract_key_path(&val, kp) {
                extracted
            } else if auto_inc {
                let generated = serde_json::Value::Number(serde_json::Number::from(next_id));
                set_key_path(&mut val, kp, generated.clone());
                let _ = self.conn.execute(
                    "UPDATE idb_stores SET next_id = ?4 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                    params![self.origin, db_name, store_name, next_id + 1],
                );
                generated
            } else {
                return Err(String::from("DataError: missing key at keyPath"));
            }
        } else if auto_inc {
            let generated = serde_json::Value::Number(serde_json::Number::from(next_id));
            let _ = self.conn.execute(
                "UPDATE idb_stores SET next_id = ?4 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                params![self.origin, db_name, store_name, next_id + 1],
            );
            generated
        } else {
            return Err(String::from(
                "DataError: key required for out-of-line store",
            ));
        };

        let key_json = serde_json::to_string(&key).map_err(|e| e.to_string())?;
        let val_json = serde_json::to_string(&val).map_err(|e| e.to_string())?;

        if fail_if_exists {
            let exists: Option<i32> = self
                .conn
                .query_row(
                    "SELECT 1 FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4",
                    params![self.origin, db_name, store_name, key_json],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if exists.is_some() {
                return Err(String::from("ConstraintError: key already exists"));
            }
        }

        // Enforce unique index constraints
        let mut idx_stmt = self
            .conn
            .prepare("SELECT key_path, is_unique FROM idb_indexes WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3")
            .map_err(|e| e.to_string())?;
        let indexes: Vec<(String, bool)> = idx_stmt
            .query_map(params![self.origin, db_name, store_name], |r| {
                Ok((r.get(0)?, r.get::<_, i32>(1)? != 0))
            })
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        for (ikp, is_uniq) in indexes {
            if is_uniq && let Some(new_ik) = extract_key_path(&val, &ikp) {
                for (ek, ev) in self.idb_all_records(db_name, store_name) {
                    if serde_json::to_string(&ek).ok().as_deref() != Some(key_json.as_str())
                        && extract_key_path(&ev, &ikp) == Some(new_ik.clone())
                    {
                        return Err(String::from("ConstraintError: unique index violation"));
                    }
                }
            }
        }

        self.conn
            .execute(
                "INSERT OR REPLACE INTO idb_records (origin, db_name, store_name, key_json, value_json) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![self.origin, db_name, store_name, key_json, val_json],
            )
            .map_err(|e| e.to_string())?;
        Ok(key)
    }

    fn idb_all_records(
        &self,
        db_name: &str,
        store_name: &str,
    ) -> Vec<(serde_json::Value, serde_json::Value)> {
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT key_json, value_json FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
        ) else {
            return Vec::new();
        };
        let mut rows: Vec<(serde_json::Value, serde_json::Value)> = stmt
            .query_map(params![self.origin, db_name, store_name], |r| {
                let k: String = r.get(0)?;
                let v: String = r.get(1)?;
                Ok((k, v))
            })
            .map(|iter| {
                iter.flatten()
                    .filter_map(|(k, v)| {
                        Some((
                            serde_json::from_str(&k).ok()?,
                            serde_json::from_str(&v).ok()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by(|(a, _), (b, _)| cmp_idb_key(a, b));
        rows
    }

    fn idb_delete(&self, db_name: &str, store_name: &str, key: &serde_json::Value) {
        if let Ok(kj) = serde_json::to_string(key) {
            let _ = self.conn.execute(
                "DELETE FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4",
                params![self.origin, db_name, store_name, kj],
            );
        }
    }

    fn idb_clear(&self, db_name: &str, store_name: &str) {
        let _ = self.conn.execute(
            "DELETE FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            params![self.origin, db_name, store_name],
        );
    }
}

fn extract_key_path(val: &serde_json::Value, path: &str) -> Option<serde_json::Value> {
    let mut cur = val;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    (!cur.is_null()).then(|| cur.clone())
}

fn set_key_path(val: &mut serde_json::Value, path: &str, key: serde_json::Value) {
    if let serde_json::Value::Object(map) = val
        && !path.contains('.')
    {
        map.insert(path.to_owned(), key);
    }
}

fn cmp_idb_key(a: &serde_json::Value, b: &serde_json::Value) -> Ordering {
    match (a, b) {
        (serde_json::Value::Number(na), serde_json::Value::Number(nb)) => na
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&nb.as_f64().unwrap_or(0.0))
            .unwrap_or(Ordering::Equal),
        (serde_json::Value::String(sa), serde_json::Value::String(sb)) => sa.cmp(sb),
        (serde_json::Value::Number(_), serde_json::Value::String(_)) => Ordering::Less,
        (serde_json::Value::String(_), serde_json::Value::Number(_)) => Ordering::Greater,
        _ => a.to_string().cmp(&b.to_string()),
    }
}

#[derive(Debug, Clone)]
struct KeyRangeFilter {
    lower: Option<serde_json::Value>,
    upper: Option<serde_json::Value>,
    lower_open: bool,
    upper_open: bool,
}

impl KeyRangeFilter {
    fn matches(&self, key: &serde_json::Value) -> bool {
        if let Some(lo) = &self.lower {
            let ord = cmp_idb_key(key, lo);
            if ord == Ordering::Less || (self.lower_open && ord == Ordering::Equal) {
                return false;
            }
        }
        if let Some(hi) = &self.upper {
            let ord = cmp_idb_key(key, hi);
            if ord == Ordering::Greater || (self.upper_open && ord == Ordering::Equal) {
                return false;
            }
        }
        true
    }
}

fn parse_key_range(vm: &mut Vm, val: JsVal) -> Option<KeyRangeFilter> {
    if val.is_nullish() {
        return None;
    }
    if let Some(oid) = val.as_obj()
        && get_prop_val(vm, oid, "__isIdbKeyRange").is_some_and(|v| vm.is_truthy(v))
    {
        let lower = get_prop_val(vm, oid, "lower")
            .filter(|v| !v.is_nullish())
            .and_then(|v| js_to_json(vm, v).ok());
        let upper = get_prop_val(vm, oid, "upper")
            .filter(|v| !v.is_nullish())
            .and_then(|v| js_to_json(vm, v).ok());
        let lower_open = get_prop_val(vm, oid, "lowerOpen").is_some_and(|v| vm.is_truthy(v));
        let upper_open = get_prop_val(vm, oid, "upperOpen").is_some_and(|v| vm.is_truthy(v));
        return Some(KeyRangeFilter {
            lower,
            upper,
            lower_open,
            upper_open,
        });
    }
    let single = js_to_json(vm, val).ok()?;
    Some(KeyRangeFilter {
        lower: Some(single.clone()),
        upper: Some(single),
        lower_open: false,
        upper_open: false,
    })
}

/// Installs `localStorage`, `sessionStorage`, `indexedDB`, and `IDBKeyRange` onto `vm`.
pub fn install_storage_and_idb(vm: &mut Vm, backend: &Rc<RefCell<OriginStorageBackend>>) {
    // localStorage
    let ls = make_storage_area(vm, backend, true);
    set_prop_val(vm, vm.global, "localStorage", JsVal::from_obj(ls));

    // sessionStorage
    let ss = make_storage_area(vm, backend, false);
    set_prop_val(vm, vm.global, "sessionStorage", JsVal::from_obj(ss));

    // IDBKeyRange static helpers
    let kr = vm.heap.alloc_plain(Some(vm.object_proto));
    def_host_fn(
        vm,
        kr,
        "only",
        Vec::new(),
        Rc::new(|vm, _this, args| {
            let v = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            Ok(make_key_range_obj(vm, v, v, false, false))
        }),
    );
    def_host_fn(
        vm,
        kr,
        "lowerBound",
        Vec::new(),
        Rc::new(|vm, _this, args| {
            let lo = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let open = args.get(1).copied().is_some_and(|v| vm.is_truthy(v));
            Ok(make_key_range_obj(vm, lo, JsVal::UNDEFINED, open, false))
        }),
    );
    def_host_fn(
        vm,
        kr,
        "upperBound",
        Vec::new(),
        Rc::new(|vm, _this, args| {
            let hi = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let open = args.get(1).copied().is_some_and(|v| vm.is_truthy(v));
            Ok(make_key_range_obj(vm, JsVal::UNDEFINED, hi, false, open))
        }),
    );
    def_host_fn(
        vm,
        kr,
        "bound",
        Vec::new(),
        Rc::new(|vm, _this, args| {
            let lo = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let hi = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
            let lo_open = args.get(2).copied().is_some_and(|v| vm.is_truthy(v));
            let hi_open = args.get(3).copied().is_some_and(|v| vm.is_truthy(v));
            Ok(make_key_range_obj(vm, lo, hi, lo_open, hi_open))
        }),
    );
    set_prop_val(vm, vm.global, "IDBKeyRange", JsVal::from_obj(kr));

    // indexedDB factory
    let idb_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, idb_proto);
    let idb_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    let bk = Rc::clone(backend);
    def_host_fn(
        vm,
        idb_obj,
        "open",
        vec![idb_proto],
        Rc::new(move |vm, _this, args| idb_open(vm, &bk, idb_proto, args)),
    );
    set_prop_val(vm, vm.global, "indexedDB", JsVal::from_obj(idb_obj));
}

fn make_storage_area(
    vm: &mut Vm,
    backend: &Rc<RefCell<OriginStorageBackend>>,
    is_local: bool,
) -> ObjId {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    let b = Rc::clone(backend);
    def_host_fn(
        vm,
        obj,
        "getItem",
        Vec::new(),
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let val = if is_local {
                b.borrow().local_get(&k)
            } else {
                b.borrow().session_kv.get(&k).cloned()
            };
            Ok(val.map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s))))
        }),
    );
    let b = Rc::clone(backend);
    def_host_fn(
        vm,
        obj,
        "setItem",
        vec![obj],
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let len = if is_local {
                let st = b.borrow();
                st.local_set(&k, &v);
                st.local_keys().len()
            } else {
                let mut st = b.borrow_mut();
                st.session_kv.insert(k, v);
                st.session_kv.len()
            };
            set_prop_val(vm, obj, "length", JsVal::from_i32(len as i32));
            Ok(JsVal::UNDEFINED)
        }),
    );
    let b = Rc::clone(backend);
    def_host_fn(
        vm,
        obj,
        "removeItem",
        vec![obj],
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let len = if is_local {
                let st = b.borrow();
                st.local_remove(&k);
                st.local_keys().len()
            } else {
                let mut st = b.borrow_mut();
                st.session_kv.remove(&k);
                st.session_kv.len()
            };
            set_prop_val(vm, obj, "length", JsVal::from_i32(len as i32));
            Ok(JsVal::UNDEFINED)
        }),
    );
    let b = Rc::clone(backend);
    def_host_fn(
        vm,
        obj,
        "clear",
        vec![obj],
        Rc::new(move |vm, _this, _args| {
            if is_local {
                b.borrow().local_clear();
            } else {
                b.borrow_mut().session_kv.clear();
            }
            set_prop_val(vm, obj, "length", JsVal::from_i32(0));
            Ok(JsVal::UNDEFINED)
        }),
    );
    let b = Rc::clone(backend);
    def_host_fn(
        vm,
        obj,
        "key",
        Vec::new(),
        Rc::new(move |vm, _this, args| {
            let idx = args.first().map_or(0, |&v| vm.to_number(v) as usize);
            let k = if is_local {
                b.borrow().local_keys().get(idx).cloned()
            } else {
                b.borrow().session_kv.keys().nth(idx).cloned()
            };
            Ok(k.map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s))))
        }),
    );
    let initial_len = if is_local {
        backend.borrow().local_keys().len()
    } else {
        0
    };
    set_prop_val(vm, obj, "length", JsVal::from_i32(initial_len as i32));
    obj
}

fn make_key_range_obj(
    vm: &mut Vm,
    lower: JsVal,
    upper: JsVal,
    lower_open: bool,
    upper_open: bool,
) -> JsVal {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "__isIdbKeyRange", JsVal::TRUE);
    set_prop_val(vm, obj, "lower", lower);
    set_prop_val(vm, obj, "upper", upper);
    set_prop_val(vm, obj, "lowerOpen", JsVal::from_bool(lower_open));
    set_prop_val(vm, obj, "upperOpen", JsVal::from_bool(upper_open));
    JsVal::from_obj(obj)
}

fn idb_open(
    vm: &mut Vm,
    backend: &Rc<RefCell<OriginStorageBackend>>,
    req_proto: ObjId,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let db_name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let requested_ver = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or(1_i64, |&v| (vm.to_number(v) as i64).max(1));

    let req = vm.heap.alloc_plain(Some(req_proto));
    set_prop_str(vm, req, "readyState", "pending");

    let db_obj = make_idb_database(vm, backend, &db_name, requested_ver, req_proto);
    let old_ver = backend.borrow().idb_get_version(&db_name);
    let needs_upgrade = requested_ver > old_ver;
    if needs_upgrade {
        backend.borrow().idb_set_version(&db_name, requested_ver);
    }

    let job = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "idb_open_deliver",
        vec![req, db_obj],
        Rc::new(move |vm, _this, _args| {
            set_prop_val(vm, req, "result", JsVal::from_obj(db_obj));
            set_prop_str(vm, req, "readyState", "done");

            if needs_upgrade {
                let up_ev = vm.heap.alloc_plain(Some(vm.event_proto));
                set_prop_str(vm, up_ev, "type", "upgradeneeded");
                set_prop_val(vm, up_ev, "target", JsVal::from_obj(req));
                set_prop_val(vm, up_ev, "oldVersion", JsVal::from_f64(old_ver as f64));
                set_prop_val(
                    vm,
                    up_ev,
                    "newVersion",
                    JsVal::from_f64(requested_ver as f64),
                );
                fire_target_event(vm, req, "upgradeneeded", JsVal::from_obj(up_ev))?;
            }

            let ok_ev = vm.heap.alloc_plain(Some(vm.event_proto));
            set_prop_str(vm, ok_ev, "type", "success");
            set_prop_val(vm, ok_ev, "target", JsVal::from_obj(req));
            fire_target_event(vm, req, "success", JsVal::from_obj(ok_ev))?;
            Ok(JsVal::UNDEFINED)
        }),
    );
    vm.event_loop
        .enqueue_microtask(JsVal::from_obj(job), Vec::new());
    Ok(JsVal::from_obj(req))
}

fn make_idb_database(
    vm: &mut Vm,
    backend: &Rc<RefCell<OriginStorageBackend>>,
    db_name: &str,
    version: i64,
    req_proto: ObjId,
) -> ObjId {
    let db = vm.heap.alloc_plain(Some(req_proto));
    set_prop_str(vm, db, "name", db_name);
    set_prop_val(vm, db, "version", JsVal::from_f64(version as f64));

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    def_host_fn(
        vm,
        db,
        "createObjectStore",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let store_name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let mut key_path = None;
            let mut auto_inc = false;
            if let Some(opts) = args.get(1).copied().and_then(JsVal::as_obj) {
                key_path = get_prop_str(vm, opts, "keyPath");
                auto_inc = get_prop_val(vm, opts, "autoIncrement").is_some_and(|v| vm.is_truthy(v));
            }
            bk.borrow()
                .idb_create_store(&dbn, &store_name, key_path.as_deref(), auto_inc);
            let store_obj = make_idb_object_store(vm, &bk, &dbn, &store_name, req_proto);
            Ok(JsVal::from_obj(store_obj))
        }),
    );

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    def_host_fn(
        vm,
        db,
        "deleteObjectStore",
        Vec::new(),
        Rc::new(move |vm, _this, args| {
            let store_name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            bk.borrow().idb_delete_store(&dbn, &store_name);
            Ok(JsVal::UNDEFINED)
        }),
    );

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    def_host_fn(
        vm,
        db,
        "transaction",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let mode = args
                .get(1)
                .filter(|v| !v.is_undefined())
                .map_or_else(|| String::from("readonly"), |&v| vm.to_string(v));
            let tx = vm.heap.alloc_plain(Some(req_proto));
            set_prop_str(vm, tx, "mode", &mode);

            let bk_tx = Rc::clone(&bk);
            let dbn_tx = dbn.clone();
            def_host_fn(
                vm,
                tx,
                "objectStore",
                vec![req_proto],
                Rc::new(move |vm, _this, args| {
                    let sname = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
                    let store = make_idb_object_store(vm, &bk_tx, &dbn_tx, &sname, req_proto);
                    Ok(JsVal::from_obj(store))
                }),
            );

            // Schedule `tx.oncomplete` after requests in this turn drain
            let done_job = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "idb_tx_complete",
                vec![tx],
                Rc::new(move |vm, _this, _args| {
                    let ev = vm.heap.alloc_plain(Some(vm.event_proto));
                    set_prop_str(vm, ev, "type", "complete");
                    set_prop_val(vm, ev, "target", JsVal::from_obj(tx));
                    fire_target_event(vm, tx, "complete", JsVal::from_obj(ev))?;
                    Ok(JsVal::UNDEFINED)
                }),
            );
            vm.event_loop
                .enqueue_microtask(JsVal::from_obj(done_job), Vec::new());
            Ok(JsVal::from_obj(tx))
        }),
    );

    def_host_fn(
        vm,
        db,
        "close",
        Vec::new(),
        Rc::new(|_vm, _this, _args| Ok(JsVal::UNDEFINED)),
    );
    db
}

fn schedule_idb_request(vm: &mut Vm, req_proto: ObjId, outcome: Result<JsVal, String>) -> ObjId {
    let req = vm.heap.alloc_plain(Some(req_proto));
    set_prop_str(vm, req, "readyState", "pending");

    let mut kept = vec![req];
    if let Ok(v) = &outcome
        && let Some(o) = v.as_obj()
    {
        kept.push(o);
    }

    let job = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "idb_req_deliver",
        kept,
        Rc::new(move |vm, _this, _args| {
            set_prop_str(vm, req, "readyState", "done");
            match &outcome {
                Ok(val) => {
                    set_prop_val(vm, req, "result", *val);
                    let ev = vm.heap.alloc_plain(Some(vm.event_proto));
                    set_prop_str(vm, ev, "type", "success");
                    set_prop_val(vm, ev, "target", JsVal::from_obj(req));
                    fire_target_event(vm, req, "success", JsVal::from_obj(ev))?;
                }
                Err(msg) => {
                    let err_obj = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, err_obj, "message", msg);
                    set_prop_val(vm, req, "error", JsVal::from_obj(err_obj));
                    let ev = vm.heap.alloc_plain(Some(vm.event_proto));
                    set_prop_str(vm, ev, "type", "error");
                    set_prop_val(vm, ev, "target", JsVal::from_obj(req));
                    fire_target_event(vm, req, "error", JsVal::from_obj(ev))?;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );
    vm.event_loop
        .enqueue_microtask(JsVal::from_obj(job), Vec::new());
    req
}

fn make_idb_object_store(
    vm: &mut Vm,
    backend: &Rc<RefCell<OriginStorageBackend>>,
    db_name: &str,
    store_name: &str,
    req_proto: ObjId,
) -> ObjId {
    let store = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, store, "name", store_name);

    // createIndex(name, keyPath, { unique })
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "createIndex",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let idx_name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let key_path = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let unique = args
                .get(2)
                .copied()
                .and_then(JsVal::as_obj)
                .and_then(|o| get_prop_val(vm, o, "unique"))
                .is_some_and(|v| vm.is_truthy(v));
            bk.borrow()
                .idb_create_index(&dbn, &sn, &idx_name, &key_path, unique);
            Ok(JsVal::from_obj(make_idb_index(
                vm, &bk, &dbn, &sn, &idx_name, req_proto,
            )))
        }),
    );

    // index(name)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "index",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let idx_name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            Ok(JsVal::from_obj(make_idb_index(
                vm, &bk, &dbn, &sn, &idx_name, req_proto,
            )))
        }),
    );

    // put(val, key?) & add(val, key?)
    for (method, fail_if_exists) in [("put", false), ("add", true)] {
        let bk = Rc::clone(backend);
        let dbn = db_name.to_owned();
        let sn = store_name.to_owned();
        def_host_fn(
            vm,
            store,
            method,
            vec![req_proto],
            Rc::new(move |vm, _this, args| {
                let val_json = js_to_json(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))?;
                let key_json = args
                    .get(1)
                    .copied()
                    .filter(|v| !v.is_undefined())
                    .map(|v| js_to_json(vm, v))
                    .transpose()?;
                let res = bk
                    .borrow()
                    .idb_put(&dbn, &sn, val_json, key_json, fail_if_exists)
                    .map(|k| json_to_js(vm, &k));
                Ok(JsVal::from_obj(schedule_idb_request(vm, req_proto, res)))
            }),
        );
    }

    // get(query)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "get",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let found = bk
                .borrow()
                .idb_all_records(&dbn, &sn)
                .into_iter()
                .find(|(k, _)| filter.as_ref().is_none_or(|f| f.matches(k)))
                .map(|(_, v)| v);
            let res = Ok(found.map_or(JsVal::UNDEFINED, |v| json_to_js(vm, &v)));
            Ok(JsVal::from_obj(schedule_idb_request(vm, req_proto, res)))
        }),
    );

    // getAll(query?)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "getAll",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let items: Vec<JsVal> = bk
                .borrow()
                .idb_all_records(&dbn, &sn)
                .into_iter()
                .filter(|(k, _)| filter.as_ref().is_none_or(|f| f.matches(k)))
                .map(|(_, v)| json_to_js(vm, &v))
                .collect();
            let arr = vm.heap.alloc_array(Some(vm.array_proto), items);
            Ok(JsVal::from_obj(schedule_idb_request(
                vm,
                req_proto,
                Ok(JsVal::from_obj(arr)),
            )))
        }),
    );

    // delete(key)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "delete",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let key = js_to_json(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))?;
            bk.borrow().idb_delete(&dbn, &sn, &key);
            Ok(JsVal::from_obj(schedule_idb_request(
                vm,
                req_proto,
                Ok(JsVal::UNDEFINED),
            )))
        }),
    );

    // clear()
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "clear",
        vec![req_proto],
        Rc::new(move |vm, _this, _args| {
            bk.borrow().idb_clear(&dbn, &sn);
            Ok(JsVal::from_obj(schedule_idb_request(
                vm,
                req_proto,
                Ok(JsVal::UNDEFINED),
            )))
        }),
    );

    // count(query?)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "count",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let n = bk
                .borrow()
                .idb_all_records(&dbn, &sn)
                .into_iter()
                .filter(|(k, _)| filter.as_ref().is_none_or(|f| f.matches(k)))
                .count();
            Ok(JsVal::from_obj(schedule_idb_request(
                vm,
                req_proto,
                Ok(JsVal::from_i32(n as i32)),
            )))
        }),
    );

    // openCursor(range?, direction?)
    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    def_host_fn(
        vm,
        store,
        "openCursor",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let dir = args
                .get(1)
                .filter(|v| !v.is_undefined())
                .map_or_else(|| String::from("next"), |&v| vm.to_string(v));
            let mut rows: Vec<(serde_json::Value, serde_json::Value, serde_json::Value)> = bk
                .borrow()
                .idb_all_records(&dbn, &sn)
                .into_iter()
                .filter(|(k, _)| filter.as_ref().is_none_or(|f| f.matches(k)))
                .map(|(k, v)| (k.clone(), k, v))
                .collect();
            if dir == "prev" {
                rows.reverse();
            }
            Ok(JsVal::from_obj(open_cursor_request(vm, req_proto, rows)))
        }),
    );

    store
}

fn make_idb_index(
    vm: &mut Vm,
    backend: &Rc<RefCell<OriginStorageBackend>>,
    db_name: &str,
    store_name: &str,
    index_name: &str,
    req_proto: ObjId,
) -> ObjId {
    let idx = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, idx, "name", index_name);

    let collect_index_rows =
        move |bk: &OriginStorageBackend,
              dbn: &str,
              sn: &str,
              iname: &str,
              filter: Option<&KeyRangeFilter>|
              -> Vec<(serde_json::Value, serde_json::Value, serde_json::Value)> {
            let Some((kp, _)) = bk.idb_index_meta(dbn, sn, iname) else {
                return Vec::new();
            };
            let mut out: Vec<(serde_json::Value, serde_json::Value, serde_json::Value)> = bk
                .idb_all_records(dbn, sn)
                .into_iter()
                .filter_map(|(pk, val)| {
                    let ik = extract_key_path(&val, &kp)?;
                    if filter.is_none_or(|f| f.matches(&ik)) {
                        Some((ik, pk, val))
                    } else {
                        None
                    }
                })
                .collect();
            out.sort_by(|(a, _, _), (b, _, _)| cmp_idb_key(a, b));
            out
        };

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    let iname = index_name.to_owned();
    def_host_fn(
        vm,
        idx,
        "get",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let found = collect_index_rows(&bk.borrow(), &dbn, &sn, &iname, filter.as_ref())
                .into_iter()
                .next()
                .map(|(_, _, v)| v);
            let res = Ok(found.map_or(JsVal::UNDEFINED, |v| json_to_js(vm, &v)));
            Ok(JsVal::from_obj(schedule_idb_request(vm, req_proto, res)))
        }),
    );

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    let iname = index_name.to_owned();
    def_host_fn(
        vm,
        idx,
        "getAll",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let items: Vec<JsVal> =
                collect_index_rows(&bk.borrow(), &dbn, &sn, &iname, filter.as_ref())
                    .into_iter()
                    .map(|(_, _, v)| json_to_js(vm, &v))
                    .collect();
            let arr = vm.heap.alloc_array(Some(vm.array_proto), items);
            Ok(JsVal::from_obj(schedule_idb_request(
                vm,
                req_proto,
                Ok(JsVal::from_obj(arr)),
            )))
        }),
    );

    let bk = Rc::clone(backend);
    let dbn = db_name.to_owned();
    let sn = store_name.to_owned();
    let iname = index_name.to_owned();
    def_host_fn(
        vm,
        idx,
        "openCursor",
        vec![req_proto],
        Rc::new(move |vm, _this, args| {
            let filter = parse_key_range(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let dir = args
                .get(1)
                .filter(|v| !v.is_undefined())
                .map_or_else(|| String::from("next"), |&v| vm.to_string(v));
            let mut rows = collect_index_rows(&bk.borrow(), &dbn, &sn, &iname, filter.as_ref());
            if dir == "prev" {
                rows.reverse();
            }
            Ok(JsVal::from_obj(open_cursor_request(vm, req_proto, rows)))
        }),
    );

    idx
}

fn open_cursor_request(
    vm: &mut Vm,
    req_proto: ObjId,
    rows: Vec<(serde_json::Value, serde_json::Value, serde_json::Value)>,
) -> ObjId {
    let req = vm.heap.alloc_plain(Some(req_proto));
    set_prop_str(vm, req, "readyState", "pending");

    let state = Rc::new(RefCell::new((rows, 0_usize)));
    enqueue_cursor_step(vm, req, state);
    req
}

type CursorRow = (serde_json::Value, serde_json::Value, serde_json::Value);
type CursorState = Rc<RefCell<(Vec<CursorRow>, usize)>>;

fn enqueue_cursor_step(vm: &mut Vm, req: ObjId, state: CursorState) {
    let job = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "idb_cursor_step",
        vec![req],
        Rc::new(move |vm, _this, _args| {
            let item = {
                let st = state.borrow();
                st.0.get(st.1).cloned()
            };
            set_prop_str(vm, req, "readyState", "done");
            if let Some((k, pk, v)) = item {
                let cursor = vm.heap.alloc_plain(Some(vm.object_proto));
                let kv = json_to_js(vm, &k);
                let pkv = json_to_js(vm, &pk);
                let vv = json_to_js(vm, &v);
                set_prop_val(vm, cursor, "key", kv);
                set_prop_val(vm, cursor, "primaryKey", pkv);
                set_prop_val(vm, cursor, "value", vv);

                let st_next = Rc::clone(&state);
                def_host_fn(
                    vm,
                    cursor,
                    "continue",
                    vec![req],
                    Rc::new(move |vm, _this, _args| {
                        st_next.borrow_mut().1 += 1;
                        enqueue_cursor_step(vm, req, Rc::clone(&st_next));
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                set_prop_val(vm, req, "result", JsVal::from_obj(cursor));
            } else {
                set_prop_val(vm, req, "result", JsVal::NULL);
            }
            let ev = vm.heap.alloc_plain(Some(vm.event_proto));
            set_prop_str(vm, ev, "type", "success");
            set_prop_val(vm, ev, "target", JsVal::from_obj(req));
            fire_target_event(vm, req, "success", JsVal::from_obj(ev))?;
            Ok(JsVal::UNDEFINED)
        }),
    );
    vm.event_loop
        .enqueue_microtask(JsVal::from_obj(job), Vec::new());
}
