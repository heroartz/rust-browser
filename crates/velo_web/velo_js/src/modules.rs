//! ES Modules (`import`/`export`) loader with pluggable `ModuleResolver` hook,
//! single-evaluation caching, and lexically isolated module environments.

use crate::compiler::compile_module;
use crate::parser::parse_script;
use crate::value::{JsVal, ObjId};
use crate::vm::{Vm, VmError};
use std::collections::HashMap;

/// Host hook resolving a module specifier relative to an optional referrer URL/path.
///
/// Returns `(canonical_key, source_code)`.
pub trait ModuleResolver {
    fn resolve(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
    ) -> Result<(String, String), String>;
}

/// Simple in-memory `ModuleResolver` supporting relative `./` and `../` specifiers.
#[derive(Debug, Default, Clone)]
pub struct MemoryModuleResolver {
    modules: HashMap<String, String>,
}

impl MemoryModuleResolver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, specifier: impl Into<String>, source: impl Into<String>) {
        self.modules.insert(specifier.into(), source.into());
    }
}

impl ModuleResolver for MemoryModuleResolver {
    fn resolve(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
    ) -> Result<(String, String), String> {
        let key = resolve_relative_specifier(specifier, referrer);
        if let Some(src) = self.modules.get(&key) {
            return Ok((key, src.clone()));
        }
        if let Some(src) = self.modules.get(specifier) {
            return Ok((specifier.to_owned(), src.clone()));
        }
        Err(format!(
            "module not found: `{specifier}` (resolved `{key}`)"
        ))
    }
}

/// Resolves relative `./` and `../` specifiers against a referrer path.
#[must_use]
pub fn resolve_relative_specifier(specifier: &str, referrer: Option<&str>) -> String {
    if !specifier.starts_with("./") && !specifier.starts_with("../") {
        return specifier.to_owned();
    }
    let Some(base) = referrer else {
        return specifier.to_owned();
    };
    let mut parts: Vec<&str> = base.split('/').collect();
    if !parts.is_empty() {
        let _ = parts.pop(); // drop filename
    }
    for seg in specifier.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Evaluates an ES Module (recursively resolving & caching imports) and returns its
/// module namespace object `ObjId`.
pub fn eval_module(
    vm: &mut Vm,
    specifier: &str,
    source: &str,
    resolver: &mut dyn ModuleResolver,
) -> Result<ObjId, VmError> {
    if let Some(&cached) = vm.module_cache.get(specifier) {
        return Ok(cached);
    }

    let stmts = parse_script(source)?;
    let compiled = compile_module(specifier, &stmts, &mut vm.heap.strings)?;

    // Allocate & register namespace before evaluating imports to guard circular graphs
    let exports_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    vm.module_cache.insert(specifier.to_owned(), exports_obj);

    let mut import_ns_vals = Vec::with_capacity(compiled.imports.len());
    for imp in &compiled.imports {
        let ns_id = if let Some(&cached) = vm.module_cache.get(&imp.specifier) {
            cached
        } else {
            let (canon_key, dep_src) = resolver
                .resolve(&imp.specifier, Some(specifier))
                .map_err(VmError::ReferenceError)?;
            if let Some(&cached) = vm.module_cache.get(&canon_key) {
                cached
            } else {
                eval_module(vm, &canon_key, &dep_src, resolver)?
            }
        };
        import_ns_vals.push(JsVal::from_obj(ns_id));
    }

    let imports_arr = vm.heap.alloc_array(Some(vm.array_proto), import_ns_vals);
    let _ = vm.invoke_chunk(
        compiled.chunk,
        Vec::new(),
        None,
        JsVal::UNDEFINED,
        &[JsVal::from_obj(imports_arr), JsVal::from_obj(exports_obj)],
    )?;
    let _ = vm.run_microtasks()?;
    Ok(exports_obj)
}
