//! AST-to-Bytecode compiler with lexical scopes, closure upvalue capture,
//! destructuring, rest/spread, `for..of`, `class`/`extends`/`super`, and `try`/`catch`/`finally`.

use crate::ast::{
    ArrayElem, AssignOp, BinOp, CallArg, ClassMethod, Expr, ImportClause, LogicalOp, ObjEntry,
    ObjKey, Param, Pattern, Stmt,
};
use crate::bytecode::{Chunk, ClassMethodSpec, Op, UpvalSpec};
use crate::heap::StrPool;
use crate::value::JsVal;
use std::collections::HashSet;
use std::rc::Rc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CompileError {
    #[error("`break` or `continue` outside loop")]
    InvalidLoopControl,
    #[error("unsupported assignment target")]
    InvalidAssignmentTarget,
    #[error("`import`/`export` syntax is only valid inside an ES module")]
    ModuleSyntaxInScript,
}

/// Extracted import request from a compiled ES Module.
#[derive(Debug, Clone)]
pub struct ModuleImportSpec {
    pub specifier: String,
    pub clauses: Vec<ImportClause>,
}

/// Compiled ES Module ready for linking and execution by `crate::modules`.
#[derive(Debug, Clone)]
pub struct CompiledModule {
    pub imports: Vec<ModuleImportSpec>,
    pub chunk: Rc<Chunk>,
}

/// Compiles a parsed script into a top-level executable `Chunk`.
pub fn compile_program(stmts: &[Stmt], strings: &mut StrPool) -> Result<Rc<Chunk>, CompileError> {
    let captured = collect_captured_names(stmts);
    let mut ctx = CompilerCtx::new("<script>", false, false, true, captured);
    ctx.compile_script_body(stmts, strings)?;
    Ok(Rc::new(ctx.chunk))
}

/// Compiles an ES Module into an isolated function `Chunk` taking `(__imports, __exports)`.
pub fn compile_module(
    name: &str,
    stmts: &[Stmt],
    strings: &mut StrPool,
) -> Result<CompiledModule, CompileError> {
    let captured = collect_captured_names(stmts);
    let mut ctx = CompilerCtx::new(name, false, false, false, captured);
    let imports = ctx.compile_module_body(stmts, strings)?;
    Ok(CompiledModule {
        imports,
        chunk: Rc::new(ctx.chunk),
    })
}

#[derive(Debug, Clone)]
struct LocalVar {
    name: String,
    slot: u16,
    depth: u32,
    is_boxed: bool,
}

#[derive(Debug)]
struct LoopCtx {
    continue_target: Option<u32>,
    continue_patches: Vec<usize>,
    break_patches: Vec<usize>,
    is_for_of: bool,
}

struct CompilerCtx {
    chunk: Chunk,
    locals: Vec<LocalVar>,
    scope_depth: u32,
    captured_by_children: HashSet<String>,
    enclosing: Option<Box<CompilerCtx>>,
    loops: Vec<LoopCtx>,
}

impl CompilerCtx {
    fn new(
        name: &str,
        is_arrow: bool,
        is_async: bool,
        is_script: bool,
        captured_by_children: HashSet<String>,
    ) -> Self {
        let mut chunk = Chunk::new(name, is_arrow, is_script);
        chunk.is_async = is_async;
        Self {
            chunk,
            locals: Vec::new(),
            scope_depth: 0,
            captured_by_children,
            enclosing: None,
            loops: Vec::new(),
        }
    }

    fn declare_local(&mut self, name: &str) -> (u16, bool) {
        if let Some(existing) = self
            .locals
            .iter()
            .rev()
            .find(|l| l.name == name && l.depth == self.scope_depth)
        {
            return (existing.slot, existing.is_boxed);
        }
        let slot = self.chunk.local_count;
        self.chunk.local_count += 1;
        let is_boxed = self.captured_by_children.contains(name);
        self.locals.push(LocalVar {
            name: name.to_owned(),
            slot,
            depth: self.scope_depth,
            is_boxed,
        });
        if is_boxed {
            self.chunk.emit(Op::BoxLocal(slot));
        }
        (slot, is_boxed)
    }

    fn resolve_local(&self, name: &str) -> Option<(u16, bool)> {
        self.locals
            .iter()
            .rev()
            .find(|l| l.name == name)
            .map(|l| (l.slot, l.is_boxed))
    }

    fn resolve_upvalue(&mut self, name: &str) -> Option<u16> {
        let enclosing = self.enclosing.as_deref_mut()?;
        if let Some((slot, _boxed)) = enclosing.resolve_local(name) {
            return Some(self.add_upvalue(UpvalSpec {
                is_local: true,
                index: slot,
            }));
        }
        if let Some(parent_upval) = enclosing.resolve_upvalue(name) {
            return Some(self.add_upvalue(UpvalSpec {
                is_local: false,
                index: parent_upval,
            }));
        }
        None
    }

    fn add_upvalue(&mut self, spec: UpvalSpec) -> u16 {
        if let Some(pos) = self.chunk.upvalues.iter().position(|u| *u == spec) {
            return pos as u16;
        }
        let idx = self.chunk.upvalues.len() as u16;
        self.chunk.upvalues.push(spec);
        idx
    }

    fn begin_scope(&mut self) {
        self.scope_depth += 1;
    }

    fn end_scope(&mut self) {
        let d = self.scope_depth;
        self.scope_depth = self.scope_depth.saturating_sub(1);
        while self.locals.last().is_some_and(|l| l.depth == d) {
            let _ = self.locals.pop();
        }
    }

    fn compile_module_body(
        &mut self,
        stmts: &[Stmt],
        strings: &mut StrPool,
    ) -> Result<Vec<ModuleImportSpec>, CompileError> {
        // Reserve parameter slots 0 (`__imports` array) and 1 (`__exports` namespace object)
        self.chunk.param_count = 2;
        self.chunk.local_count = 2;
        let imports_slot = 0_u16;
        let exports_slot = 1_u16;

        let mut imports: Vec<ModuleImportSpec> = Vec::new();
        let mut export_pairs: Vec<(String, String)> = Vec::new();

        // 1. Collect & bind all `import` declarations from `__imports[idx]`
        for stmt in stmts {
            if let Stmt::Import { clauses, specifier } = stmt {
                let spec_idx = imports.len();
                imports.push(ModuleImportSpec {
                    specifier: specifier.clone(),
                    clauses: clauses.clone(),
                });
                for clause in clauses {
                    match clause {
                        ImportClause::Default(local) => {
                            let def_k = strings.intern("default");
                            let ic = self.chunk.alloc_ic();
                            self.chunk.emit(Op::GetLocal(imports_slot));
                            let c = self.chunk.add_const(JsVal::from_i32(spec_idx as i32));
                            self.chunk.emit(Op::Const(c));
                            self.chunk.emit(Op::GetIndex);
                            self.chunk.emit(Op::GetPropIc { key: def_k, ic });
                            self.compile_bind_pattern(
                                &Pattern::Ident(local.clone()),
                                false,
                                strings,
                            )?;
                        }
                        ImportClause::Namespace(local) => {
                            self.chunk.emit(Op::GetLocal(imports_slot));
                            let c = self.chunk.add_const(JsVal::from_i32(spec_idx as i32));
                            self.chunk.emit(Op::Const(c));
                            self.chunk.emit(Op::GetIndex);
                            self.compile_bind_pattern(
                                &Pattern::Ident(local.clone()),
                                false,
                                strings,
                            )?;
                        }
                        ImportClause::Named(pairs) => {
                            for (imported, local) in pairs {
                                let key = strings.intern(imported);
                                let ic = self.chunk.alloc_ic();
                                self.chunk.emit(Op::GetLocal(imports_slot));
                                let c = self.chunk.add_const(JsVal::from_i32(spec_idx as i32));
                                self.chunk.emit(Op::Const(c));
                                self.chunk.emit(Op::GetIndex);
                                self.chunk.emit(Op::GetPropIc { key, ic });
                                self.compile_bind_pattern(
                                    &Pattern::Ident(local.clone()),
                                    false,
                                    strings,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        // 1b. Pre-declare top-level `let`/`const`/`var`/`class` locals so hoisted functions capture them!
        for stmt in stmts {
            let mut declared = Vec::new();
            match stmt {
                Stmt::VarDecl { .. } | Stmt::ClassDecl { .. } => {
                    collect_declared_names(stmt, &mut declared);
                }
                Stmt::ExportDecl(inner) if !matches!(inner.as_ref(), Stmt::FunctionDecl { .. }) => {
                    collect_declared_names(inner, &mut declared);
                }
                _ => {}
            }
            for (local_name, _) in declared {
                let _ = self.declare_local(&local_name);
            }
        }

        // 2. Hoist top-level function declarations (plain and `export function`)
        for stmt in stmts {
            match stmt {
                Stmt::FunctionDecl {
                    name,
                    params,
                    body,
                    is_async,
                } => {
                    self.compile_function_decl(name, params, body, *is_async, strings)?;
                }
                Stmt::ExportDecl(inner) => {
                    if let Stmt::FunctionDecl {
                        name,
                        params,
                        body,
                        is_async,
                    } = inner.as_ref()
                    {
                        self.compile_function_decl(name, params, body, *is_async, strings)?;
                        export_pairs.push((name.clone(), name.clone()));
                    }
                }
                _ => {}
            }
        }

        // 3. Compile module body statements
        for stmt in stmts {
            match stmt {
                Stmt::Import { .. } | Stmt::FunctionDecl { .. } => {}
                Stmt::ExportDecl(inner) => {
                    if matches!(inner.as_ref(), Stmt::FunctionDecl { .. }) {
                        continue;
                    }
                    collect_declared_names(inner, &mut export_pairs);
                    self.compile_stmt(inner, strings)?;
                }
                Stmt::ExportNamed(pairs) => {
                    export_pairs.extend(pairs.iter().cloned());
                }
                Stmt::ExportDefault(expr) => {
                    let def_k = strings.intern("default");
                    let ic = self.chunk.alloc_ic();
                    self.chunk.emit(Op::GetLocal(exports_slot));
                    self.compile_expr(expr, strings)?;
                    self.chunk.emit(Op::SetPropIc { key: def_k, ic });
                    self.chunk.emit(Op::Pop);
                }
                other => {
                    self.compile_stmt(other, strings)?;
                }
            }
        }

        // 4. Populate `__exports[exported] = local`
        for (local, exported) in export_pairs {
            let key = strings.intern(&exported);
            let ic = self.chunk.alloc_ic();
            self.chunk.emit(Op::GetLocal(exports_slot));
            self.compile_load_ident(&local, strings);
            self.chunk.emit(Op::SetPropIc { key, ic });
            self.chunk.emit(Op::Pop);
        }

        self.chunk.emit(Op::GetLocal(exports_slot));
        self.chunk.emit(Op::Return);
        Ok(imports)
    }

    fn compile_script_body(
        &mut self,
        stmts: &[Stmt],
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        // Hoist top-level `function` declarations
        for stmt in stmts {
            if let Stmt::FunctionDecl {
                name,
                params,
                body,
                is_async,
            } = stmt
            {
                self.compile_function_decl(name, params, body, *is_async, strings)?;
            }
        }

        // Track last expression statement as script completion value
        let last_idx = stmts.len().saturating_sub(1);
        let mut emitted_completion = false;
        for (idx, stmt) in stmts.iter().enumerate() {
            if matches!(stmt, Stmt::FunctionDecl { .. }) {
                continue;
            }
            if idx == last_idx
                && let Stmt::Expr(expr) = stmt
            {
                self.compile_expr(expr, strings)?;
                self.chunk.emit(Op::Return);
                emitted_completion = true;
            } else {
                self.compile_stmt(stmt, strings)?;
            }
        }
        if !emitted_completion {
            self.chunk.emit(Op::Undefined);
            self.chunk.emit(Op::Return);
        }
        Ok(())
    }

    fn compile_fn_body(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        // Allocate parameter slots (VM populates slots 0..param_count with incoming args)
        let mut param_slots: Vec<(u16, bool, &Param)> = Vec::new();
        for p in params {
            if p.is_rest {
                self.chunk.has_rest_param = true;
            } else {
                self.chunk.param_count += 1;
            }
            let raw_slot = self.chunk.local_count;
            self.chunk.local_count += 1;
            if let Pattern::Ident(name) = &p.pat {
                let is_boxed = self.captured_by_children.contains(name);
                self.locals.push(LocalVar {
                    name: name.clone(),
                    slot: raw_slot,
                    depth: 0,
                    is_boxed,
                });
                param_slots.push((raw_slot, is_boxed, p));
            } else {
                param_slots.push((raw_slot, false, p));
            }
        }

        // Apply default parameter values, boxing, and destructuring patterns
        for (slot, is_boxed, p) in param_slots {
            if let Some(def_expr) = &p.default {
                self.chunk.emit(Op::GetLocal(slot));
                let skip = self.chunk.emit(Op::JumpIfNotNullish(0));
                self.compile_expr(def_expr, strings)?;
                self.chunk.emit(Op::SetLocal(slot));
                self.chunk.emit(Op::Pop);
                self.chunk.patch_jump(skip);
            }
            if is_boxed {
                // Box parameter cell while preserving its incoming value
                self.chunk.emit(Op::GetLocal(slot));
                self.chunk.emit(Op::BoxLocal(slot));
                self.chunk.emit(Op::SetBoxed(slot));
                self.chunk.emit(Op::Pop);
            } else if !matches!(p.pat, Pattern::Ident(_)) {
                self.chunk.emit(Op::GetLocal(slot));
                self.compile_bind_pattern(&p.pat, false, strings)?;
            }
        }

        // Hoist inner function declarations
        for stmt in body {
            if let Stmt::FunctionDecl {
                name,
                params,
                body,
                is_async,
            } = stmt
            {
                self.compile_function_decl(name, params, body, *is_async, strings)?;
            }
        }
        for stmt in body {
            if !matches!(stmt, Stmt::FunctionDecl { .. }) {
                self.compile_stmt(stmt, strings)?;
            }
        }
        self.chunk.emit(Op::Undefined);
        self.chunk.emit(Op::Return);
        Ok(())
    }

    fn compile_function_decl(
        &mut self,
        name: &str,
        params: &[Param],
        body: &[Stmt],
        is_async: bool,
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        let is_global = self.chunk.is_script && self.scope_depth == 0;
        let local_target = if is_global {
            None
        } else {
            Some(self.declare_local(name))
        };
        let sub_idx =
            self.compile_child_function(Some(name), params, body, false, is_async, strings)?;
        self.chunk.emit(Op::MakeClosure(sub_idx));
        if let Some((slot, boxed)) = local_target {
            if boxed {
                self.chunk.emit(Op::SetBoxed(slot));
            } else {
                self.chunk.emit(Op::SetLocal(slot));
            }
            self.chunk.emit(Op::Pop);
        } else {
            let sid = strings.intern(name);
            self.chunk.emit(Op::DefGlobal(sid));
            self.chunk.emit(Op::Pop);
        }
        Ok(())
    }

    fn compile_child_function(
        &mut self,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
        is_arrow: bool,
        is_async: bool,
        strings: &mut StrPool,
    ) -> Result<u16, CompileError> {
        let captured = collect_captured_names(body);
        let child_name = name.unwrap_or("<anonymous>");
        let mut child = CompilerCtx::new(child_name, is_arrow, is_async, false, captured);

        // Temporarily move `self` into `child.enclosing` so `resolve_upvalue` sees our scopes!
        let parent_placeholder = CompilerCtx::new("", false, false, false, HashSet::new());
        let parent_owned = std::mem::replace(self, parent_placeholder);
        child.enclosing = Some(Box::new(parent_owned));

        let res = child.compile_fn_body(params, body, strings);

        // Restore `self` unconditionally
        if let Some(restored) = child.enclosing.take() {
            *self = *restored;
        }
        res?;

        let idx = self.chunk.sub_chunks.len() as u16;
        self.chunk.sub_chunks.push(Rc::new(child.chunk));
        Ok(idx)
    }

    fn compile_stmt(&mut self, stmt: &Stmt, strings: &mut StrPool) -> Result<(), CompileError> {
        match stmt {
            Stmt::Empty => {}
            Stmt::Expr(expr) => {
                self.compile_expr(expr, strings)?;
                self.chunk.emit(Op::Pop);
            }
            Stmt::Block(stmts) => {
                self.begin_scope();
                for s in stmts {
                    self.compile_stmt(s, strings)?;
                }
                self.end_scope();
            }
            Stmt::VarDecl { decls, .. } => {
                let as_global = self.chunk.is_script && self.scope_depth == 0;
                for (pat, init) in decls {
                    if let Some(expr) = init {
                        self.compile_expr(expr, strings)?;
                    } else {
                        self.chunk.emit(Op::Undefined);
                    }
                    self.compile_bind_pattern(pat, as_global, strings)?;
                }
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.compile_expr(cond, strings)?;
                let jump_else = self.chunk.emit(Op::JumpIfFalse(0));
                self.compile_stmt(then_branch, strings)?;
                if let Some(eb) = else_branch {
                    let jump_end = self.chunk.emit(Op::Jump(0));
                    self.chunk.patch_jump(jump_else);
                    self.compile_stmt(eb, strings)?;
                    self.chunk.patch_jump(jump_end);
                } else {
                    self.chunk.patch_jump(jump_else);
                }
            }
            Stmt::While { cond, body } => {
                let loop_start = self.chunk.code.len() as u32;
                self.loops.push(LoopCtx {
                    continue_target: Some(loop_start),
                    continue_patches: Vec::new(),
                    break_patches: Vec::new(),
                    is_for_of: false,
                });
                self.compile_expr(cond, strings)?;
                let exit_jump = self.chunk.emit(Op::JumpIfFalse(0));
                self.compile_stmt(body, strings)?;
                self.chunk.emit(Op::Jump(loop_start));
                self.chunk.patch_jump(exit_jump);
                if let Some(ctx) = self.loops.pop() {
                    for bp in ctx.break_patches {
                        self.chunk.patch_jump(bp);
                    }
                }
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
            } => {
                self.begin_scope();
                if let Some(init_stmt) = init {
                    self.compile_stmt(init_stmt, strings)?;
                }
                let cond_start = self.chunk.code.len() as u32;
                let exit_jump = if let Some(c) = cond {
                    self.compile_expr(c, strings)?;
                    Some(self.chunk.emit(Op::JumpIfFalse(0)))
                } else {
                    None
                };
                self.loops.push(LoopCtx {
                    continue_target: None,
                    continue_patches: Vec::new(),
                    break_patches: Vec::new(),
                    is_for_of: false,
                });
                self.compile_stmt(body, strings)?;
                let update_start = self.chunk.code.len() as u32;
                if let Some(ctx) = self.loops.last_mut() {
                    for cp in ctx.continue_patches.drain(..) {
                        if let Op::Jump(t) = &mut self.chunk.code[cp] {
                            *t = update_start;
                        }
                    }
                }
                if let Some(u) = update {
                    self.compile_expr(u, strings)?;
                    self.chunk.emit(Op::Pop);
                }
                self.chunk.emit(Op::Jump(cond_start));
                if let Some(ej) = exit_jump {
                    self.chunk.patch_jump(ej);
                }
                if let Some(ctx) = self.loops.pop() {
                    for bp in ctx.break_patches {
                        self.chunk.patch_jump(bp);
                    }
                }
                self.end_scope();
            }
            Stmt::ForOf {
                kind,
                target,
                iterable,
                body,
            } => {
                self.begin_scope();
                self.compile_expr(iterable, strings)?;
                self.chunk.emit(Op::IterInit);
                let loop_start = self.chunk.code.len() as u32;
                let exit_jump = self.chunk.emit(Op::IterNext(0));
                if kind.is_some() {
                    self.compile_bind_pattern(target, false, strings)?;
                } else if let Pattern::Ident(name) = target {
                    self.compile_store_ident(name, strings);
                    self.chunk.emit(Op::Pop);
                } else {
                    self.compile_bind_pattern(target, false, strings)?;
                }
                self.loops.push(LoopCtx {
                    continue_target: Some(loop_start),
                    continue_patches: Vec::new(),
                    break_patches: Vec::new(),
                    is_for_of: true,
                });
                self.compile_stmt(body, strings)?;
                self.chunk.emit(Op::Jump(loop_start));
                self.chunk.patch_jump(exit_jump);
                if let Some(ctx) = self.loops.pop() {
                    for bp in ctx.break_patches {
                        self.chunk.patch_jump(bp);
                    }
                }
                self.end_scope();
            }
            Stmt::Break => {
                let is_for_of = self
                    .loops
                    .last()
                    .ok_or(CompileError::InvalidLoopControl)?
                    .is_for_of;
                if is_for_of {
                    self.chunk.emit(Op::IterClose);
                }
                let j = self.chunk.emit(Op::Jump(0));
                if let Some(ctx) = self.loops.last_mut() {
                    ctx.break_patches.push(j);
                }
            }
            Stmt::Continue => {
                let target = self
                    .loops
                    .last()
                    .ok_or(CompileError::InvalidLoopControl)?
                    .continue_target;
                if let Some(t) = target {
                    self.chunk.emit(Op::Jump(t));
                } else {
                    let j = self.chunk.emit(Op::Jump(0));
                    if let Some(ctx) = self.loops.last_mut() {
                        ctx.continue_patches.push(j);
                    }
                }
            }
            Stmt::Return(expr) => {
                if let Some(e) = expr {
                    self.compile_expr(e, strings)?;
                } else {
                    self.chunk.emit(Op::Undefined);
                }
                self.chunk.emit(Op::Return);
            }
            Stmt::Throw(expr) => {
                self.compile_expr(expr, strings)?;
                self.chunk.emit(Op::Throw);
            }
            Stmt::Try {
                body,
                catch_param,
                catch_body,
                finally_body,
            } => {
                let try_op_idx = self.chunk.emit(Op::PushTry {
                    catch_ip: None,
                    finally_ip: None,
                });
                self.begin_scope();
                for s in body {
                    self.compile_stmt(s, strings)?;
                }
                self.end_scope();
                self.chunk.emit(Op::PopTry);
                let jump_to_finally = self.chunk.emit(Op::Jump(0));

                let catch_start = if let Some(cbody) = catch_body {
                    let ip = self.chunk.code.len() as u32;
                    self.begin_scope();
                    if let Some(param) = catch_param {
                        let (slot, boxed) = self.declare_local(param);
                        if boxed {
                            self.chunk.emit(Op::SetBoxed(slot));
                        } else {
                            self.chunk.emit(Op::SetLocal(slot));
                        }
                        self.chunk.emit(Op::Pop);
                    } else {
                        self.chunk.emit(Op::Pop);
                    }
                    for s in cbody {
                        self.compile_stmt(s, strings)?;
                    }
                    self.end_scope();
                    Some(ip)
                } else {
                    None
                };

                self.chunk.patch_jump(jump_to_finally);
                let finally_start = if let Some(fbody) = finally_body {
                    let ip = self.chunk.code.len() as u32;
                    self.begin_scope();
                    for s in fbody {
                        self.compile_stmt(s, strings)?;
                    }
                    self.end_scope();
                    self.chunk.emit(Op::EndFinally);
                    Some(ip)
                } else {
                    None
                };

                self.chunk.code[try_op_idx] = Op::PushTry {
                    catch_ip: catch_start,
                    finally_ip: finally_start,
                };
            }
            Stmt::FunctionDecl {
                name,
                params,
                body,
                is_async,
            } => {
                self.compile_function_decl(name, params, body, *is_async, strings)?;
            }
            Stmt::ClassDecl {
                name,
                super_class,
                constructor,
                methods,
            } => {
                self.compile_class_decl(
                    name,
                    super_class.as_ref(),
                    constructor.as_ref(),
                    methods,
                    strings,
                )?;
            }
            Stmt::Import { .. }
            | Stmt::ExportDecl(_)
            | Stmt::ExportDefault(_)
            | Stmt::ExportNamed(_) => {
                return Err(CompileError::ModuleSyntaxInScript);
            }
        }
        Ok(())
    }

    fn compile_class_decl(
        &mut self,
        name: &str,
        super_class: Option<&Expr>,
        constructor: Option<&(Vec<Param>, Vec<Stmt>)>,
        methods: &[ClassMethod],
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        let has_super = super_class.is_some();
        if let Some(sc) = super_class {
            self.compile_expr(sc, strings)?;
        }
        let ctor_chunk = if let Some((params, body)) = constructor {
            Some(self.compile_child_function(Some(name), params, body, false, false, strings)?)
        } else {
            None
        };
        let mut method_specs = Vec::with_capacity(methods.len());
        for m in methods {
            let chunk_idx = self.compile_child_function(
                Some(&m.name),
                &m.params,
                &m.body,
                false,
                m.is_async,
                strings,
            )?;
            method_specs.push(ClassMethodSpec {
                name: strings.intern(&m.name),
                chunk_idx,
                is_static: m.is_static,
            });
        }
        let class_name_id = strings.intern(name);
        self.chunk.emit(Op::BuildClass {
            name: class_name_id,
            has_super,
            ctor_chunk,
            methods: method_specs,
        });

        let is_global = self.chunk.is_script && self.scope_depth == 0;
        if is_global {
            self.chunk.emit(Op::DefGlobal(class_name_id));
            self.chunk.emit(Op::Pop);
        } else {
            let (slot, boxed) = self.declare_local(name);
            if boxed {
                self.chunk.emit(Op::SetBoxed(slot));
            } else {
                self.chunk.emit(Op::SetLocal(slot));
            }
            self.chunk.emit(Op::Pop);
        }
        Ok(())
    }

    /// Consumes value on top of stack and binds it into `pat` (supports nested destructuring + defaults + rest).
    fn compile_bind_pattern(
        &mut self,
        pat: &Pattern,
        as_global: bool,
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        match pat {
            Pattern::Ident(name) => {
                if as_global {
                    let sid = strings.intern(name);
                    self.chunk.emit(Op::DefGlobal(sid));
                    self.chunk.emit(Op::Pop);
                } else {
                    let (slot, boxed) = self.declare_local(name);
                    if boxed {
                        self.chunk.emit(Op::SetBoxed(slot));
                    } else {
                        self.chunk.emit(Op::SetLocal(slot));
                    }
                    self.chunk.emit(Op::Pop);
                }
            }
            Pattern::Array { elems, rest } => {
                for (idx, item) in elems.iter().enumerate() {
                    let Some(pwd) = item else {
                        continue;
                    };
                    self.chunk.emit(Op::Dup);
                    let c = self.chunk.add_const(JsVal::from_i32(idx as i32));
                    self.chunk.emit(Op::Const(c));
                    self.chunk.emit(Op::GetIndex);
                    if let Some(def) = &pwd.default {
                        self.chunk.emit(Op::Dup);
                        let skip = self.chunk.emit(Op::JumpIfNotNullish(0));
                        self.chunk.emit(Op::Pop);
                        self.compile_expr(def, strings)?;
                        self.chunk.patch_jump(skip);
                    }
                    self.compile_bind_pattern(&pwd.pat, as_global, strings)?;
                }
                if let Some(rest_pat) = rest {
                    self.chunk.emit(Op::Dup);
                    self.chunk.emit(Op::ArraySliceFrom(elems.len() as u16));
                    self.compile_bind_pattern(rest_pat, as_global, strings)?;
                }
                self.chunk.emit(Op::Pop);
            }
            Pattern::Object { props, rest } => {
                let mut excluded_keys = Vec::with_capacity(props.len());
                for prop in props {
                    let key_id = strings.intern(&prop.key);
                    excluded_keys.push(key_id);
                    let ic = self.chunk.alloc_ic();
                    self.chunk.emit(Op::Dup);
                    self.chunk.emit(Op::GetPropIc { key: key_id, ic });
                    if let Some(def) = &prop.default {
                        self.chunk.emit(Op::Dup);
                        let skip = self.chunk.emit(Op::JumpIfNotNullish(0));
                        self.chunk.emit(Op::Pop);
                        self.compile_expr(def, strings)?;
                        self.chunk.patch_jump(skip);
                    }
                    self.compile_bind_pattern(&prop.pat, as_global, strings)?;
                }
                if let Some(rest_name) = rest {
                    self.chunk.emit(Op::Dup);
                    self.chunk.emit(Op::ObjectRest(excluded_keys));
                    self.compile_bind_pattern(
                        &Pattern::Ident(rest_name.clone()),
                        as_global,
                        strings,
                    )?;
                }
                self.chunk.emit(Op::Pop);
            }
        }
        Ok(())
    }

    fn compile_load_ident(&mut self, name: &str, strings: &mut StrPool) {
        if let Some((slot, boxed)) = self.resolve_local(name) {
            if boxed {
                self.chunk.emit(Op::GetBoxed(slot));
            } else {
                self.chunk.emit(Op::GetLocal(slot));
            }
        } else if let Some(upval) = self.resolve_upvalue(name) {
            self.chunk.emit(Op::GetUpval(upval));
        } else {
            let sid = strings.intern(name);
            self.chunk.emit(Op::GetGlobal(sid));
        }
    }

    fn compile_store_ident(&mut self, name: &str, strings: &mut StrPool) {
        if let Some((slot, boxed)) = self.resolve_local(name) {
            if boxed {
                self.chunk.emit(Op::SetBoxed(slot));
            } else {
                self.chunk.emit(Op::SetLocal(slot));
            }
        } else if let Some(upval) = self.resolve_upvalue(name) {
            self.chunk.emit(Op::SetUpval(upval));
        } else {
            let sid = strings.intern(name);
            self.chunk.emit(Op::SetGlobal(sid));
        }
    }

    fn compile_expr(&mut self, expr: &Expr, strings: &mut StrPool) -> Result<(), CompileError> {
        match expr {
            Expr::Num(n) => {
                let c = self.chunk.add_const(JsVal::from_f64(*n));
                self.chunk.emit(Op::Const(c));
            }
            Expr::Str(s) => {
                let sid = strings.intern(s);
                let c = self.chunk.add_const(JsVal::from_str(sid));
                self.chunk.emit(Op::Const(c));
            }
            Expr::Bool(true) => {
                self.chunk.emit(Op::True);
            }
            Expr::Bool(false) => {
                self.chunk.emit(Op::False);
            }
            Expr::Null => {
                self.chunk.emit(Op::Null);
            }
            Expr::Undefined => {
                self.chunk.emit(Op::Undefined);
            }
            Expr::This | Expr::Super => {
                self.chunk.emit(Op::GetThis);
            }
            Expr::Regex(pat, flags) => {
                let p = strings.intern(pat);
                let f = strings.intern(flags);
                self.chunk.emit(Op::NewRegex {
                    pattern: p,
                    flags: f,
                });
            }
            Expr::Ident(name) => {
                self.compile_load_ident(name, strings);
            }
            Expr::Template { quasis, exprs } => {
                let first = strings.intern(&quasis[0]);
                let c0 = self.chunk.add_const(JsVal::from_str(first));
                self.chunk.emit(Op::Const(c0));
                for (idx, e) in exprs.iter().enumerate() {
                    self.compile_expr(e, strings)?;
                    self.chunk.emit(Op::Binary(BinOp::Add));
                    if let Some(q) = quasis.get(idx + 1)
                        && !q.is_empty()
                    {
                        let qid = strings.intern(q);
                        let cq = self.chunk.add_const(JsVal::from_str(qid));
                        self.chunk.emit(Op::Const(cq));
                        self.chunk.emit(Op::Binary(BinOp::Add));
                    }
                }
            }
            Expr::Array(elems) => {
                let has_spread = elems.iter().any(|e| matches!(e, ArrayElem::Spread(_)));
                if has_spread {
                    self.chunk.emit(Op::NewArray(0));
                    for e in elems {
                        match e {
                            ArrayElem::Expr(ex) => {
                                self.compile_expr(ex, strings)?;
                                self.chunk.emit(Op::ArrayPush);
                            }
                            ArrayElem::Spread(ex) => {
                                self.compile_expr(ex, strings)?;
                                self.chunk.emit(Op::ArraySpread);
                            }
                        }
                    }
                } else {
                    for e in elems {
                        if let ArrayElem::Expr(ex) = e {
                            self.compile_expr(ex, strings)?;
                        }
                    }
                    self.chunk.emit(Op::NewArray(elems.len() as u16));
                }
            }
            Expr::Object(entries) => {
                self.chunk.emit(Op::NewObject);
                for entry in entries {
                    match entry {
                        ObjEntry::Prop { key, value } => match key {
                            ObjKey::Ident(k) => {
                                self.chunk.emit(Op::Dup);
                                self.compile_expr(value, strings)?;
                                let kid = strings.intern(k);
                                let ic = self.chunk.alloc_ic();
                                self.chunk.emit(Op::SetPropIc { key: kid, ic });
                                self.chunk.emit(Op::Pop);
                            }
                            ObjKey::Computed(kexpr) => {
                                self.chunk.emit(Op::Dup);
                                self.compile_expr(kexpr, strings)?;
                                self.compile_expr(value, strings)?;
                                self.chunk.emit(Op::SetIndex);
                                self.chunk.emit(Op::Pop);
                            }
                        },
                        ObjEntry::Spread(ex) => {
                            self.compile_expr(ex, strings)?;
                            self.chunk.emit(Op::ObjectSpread);
                        }
                    }
                }
            }
            Expr::Function {
                name,
                params,
                body,
                is_arrow,
                is_async,
            } => {
                let sub = self.compile_child_function(
                    name.as_deref(),
                    params,
                    body,
                    *is_arrow,
                    *is_async,
                    strings,
                )?;
                self.chunk.emit(Op::MakeClosure(sub));
            }
            Expr::Await(inner) => {
                self.compile_expr(inner, strings)?;
                self.chunk.emit(Op::Await);
            }
            Expr::Unary { op, arg } => {
                self.compile_expr(arg, strings)?;
                self.chunk.emit(Op::Unary(*op));
            }
            Expr::Delete(inner) => match inner.as_ref() {
                Expr::Member { object, prop, .. } => {
                    self.compile_expr(object, strings)?;
                    let kid = strings.intern(prop);
                    self.chunk.emit(Op::DeleteProp(kid));
                }
                Expr::Index { object, index, .. } => {
                    self.compile_expr(object, strings)?;
                    self.compile_expr(index, strings)?;
                    self.chunk.emit(Op::DeleteIndex);
                }
                _ => {
                    self.compile_expr(inner, strings)?;
                    self.chunk.emit(Op::Pop);
                    self.chunk.emit(Op::True);
                }
            },
            Expr::Update {
                op_inc,
                prefix,
                target,
            } => {
                let bin_op = if *op_inc { BinOp::Add } else { BinOp::Sub };
                let one = self.chunk.add_const(JsVal::from_i32(1));
                match target.as_ref() {
                    Expr::Ident(name) => {
                        self.compile_load_ident(name, strings);
                        if !*prefix {
                            self.chunk.emit(Op::Dup);
                        }
                        self.chunk.emit(Op::Const(one));
                        self.chunk.emit(Op::Binary(bin_op));
                        self.compile_store_ident(name, strings);
                        if !*prefix {
                            self.chunk.emit(Op::Pop);
                        }
                    }
                    Expr::Member { object, prop, .. } => {
                        let key = strings.intern(prop);
                        let ic_get = self.chunk.alloc_ic();
                        let ic_set = self.chunk.alloc_ic();
                        self.compile_expr(object, strings)?;
                        self.chunk.emit(Op::Dup);
                        self.chunk.emit(Op::GetPropIc { key, ic: ic_get });
                        self.chunk.emit(Op::Const(one));
                        self.chunk.emit(Op::Binary(bin_op));
                        self.chunk.emit(Op::SetPropIc { key, ic: ic_set });
                        if !*prefix {
                            let inv = if *op_inc { BinOp::Sub } else { BinOp::Add };
                            self.chunk.emit(Op::Const(one));
                            self.chunk.emit(Op::Binary(inv));
                        }
                    }
                    _ => return Err(CompileError::InvalidAssignmentTarget),
                }
            }
            Expr::Binary { op, left, right } => {
                self.compile_expr(left, strings)?;
                self.compile_expr(right, strings)?;
                self.chunk.emit(Op::Binary(*op));
            }
            Expr::Logical { op, left, right } => {
                self.compile_expr(left, strings)?;
                self.chunk.emit(Op::Dup);
                let skip = match op {
                    LogicalOp::And => self.chunk.emit(Op::JumpIfFalse(0)),
                    LogicalOp::Or => self.chunk.emit(Op::JumpIfTrue(0)),
                    LogicalOp::Nullish => self.chunk.emit(Op::JumpIfNotNullish(0)),
                };
                self.chunk.emit(Op::Pop);
                self.compile_expr(right, strings)?;
                self.chunk.patch_jump(skip);
            }
            Expr::Cond {
                test,
                consequent,
                alternate,
            } => {
                self.compile_expr(test, strings)?;
                let jump_alt = self.chunk.emit(Op::JumpIfFalse(0));
                self.compile_expr(consequent, strings)?;
                let jump_end = self.chunk.emit(Op::Jump(0));
                self.chunk.patch_jump(jump_alt);
                self.compile_expr(alternate, strings)?;
                self.chunk.patch_jump(jump_end);
            }
            Expr::Assign { op, target, value } => {
                self.compile_assign(*op, target, value, strings)?;
            }
            Expr::Member {
                object,
                prop,
                optional,
            } => {
                if matches!(object.as_ref(), Expr::Super) {
                    let kid = strings.intern(prop);
                    self.chunk.emit(Op::GetSuperProp(kid));
                } else {
                    self.compile_expr(object, strings)?;
                    let kid = strings.intern(prop);
                    let ic = self.chunk.alloc_ic();
                    if *optional {
                        self.chunk.emit(Op::Dup);
                        let is_nullish = self.chunk.emit(Op::JumpIfNullish(0));
                        self.chunk.emit(Op::GetPropIc { key: kid, ic });
                        let end = self.chunk.emit(Op::Jump(0));
                        self.chunk.patch_jump(is_nullish);
                        self.chunk.emit(Op::Pop);
                        self.chunk.emit(Op::Undefined);
                        self.chunk.patch_jump(end);
                    } else {
                        self.chunk.emit(Op::GetPropIc { key: kid, ic });
                    }
                }
            }
            Expr::Index {
                object,
                index,
                optional,
            } => {
                self.compile_expr(object, strings)?;
                if *optional {
                    self.chunk.emit(Op::Dup);
                    let is_nullish = self.chunk.emit(Op::JumpIfNullish(0));
                    self.compile_expr(index, strings)?;
                    self.chunk.emit(Op::GetIndex);
                    let end = self.chunk.emit(Op::Jump(0));
                    self.chunk.patch_jump(is_nullish);
                    self.chunk.emit(Op::Pop);
                    self.chunk.emit(Op::Undefined);
                    self.chunk.patch_jump(end);
                } else {
                    self.compile_expr(index, strings)?;
                    self.chunk.emit(Op::GetIndex);
                }
            }
            Expr::Call {
                callee,
                args,
                optional,
            } => {
                self.compile_call(callee, args, *optional, strings)?;
            }
            Expr::New { callee, args } => {
                self.compile_expr(callee, strings)?;
                let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                if has_spread {
                    self.compile_spread_args_array(args, strings)?;
                    self.chunk.emit(Op::NewSpread);
                } else {
                    for a in args {
                        if let CallArg::Expr(e) = a {
                            self.compile_expr(e, strings)?;
                        }
                    }
                    self.chunk.emit(Op::New(args.len() as u16));
                }
            }
        }
        Ok(())
    }

    fn compile_assign(
        &mut self,
        op: AssignOp,
        target: &Expr,
        value: &Expr,
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        let compound_bin = match op {
            AssignOp::Assign => None,
            AssignOp::AddAssign => Some(BinOp::Add),
            AssignOp::SubAssign => Some(BinOp::Sub),
            AssignOp::MulAssign => Some(BinOp::Mul),
            AssignOp::DivAssign => Some(BinOp::Div),
            AssignOp::ModAssign => Some(BinOp::Mod),
        };

        match target {
            Expr::Ident(name) => {
                if let Some(bin) = compound_bin {
                    self.compile_load_ident(name, strings);
                    self.compile_expr(value, strings)?;
                    self.chunk.emit(Op::Binary(bin));
                } else {
                    self.compile_expr(value, strings)?;
                }
                self.compile_store_ident(name, strings);
            }
            Expr::Member { object, prop, .. } => {
                let key = strings.intern(prop);
                let ic_set = self.chunk.alloc_ic();
                self.compile_expr(object, strings)?;
                if let Some(bin) = compound_bin {
                    let ic_get = self.chunk.alloc_ic();
                    self.chunk.emit(Op::Dup);
                    self.chunk.emit(Op::GetPropIc { key, ic: ic_get });
                    self.compile_expr(value, strings)?;
                    self.chunk.emit(Op::Binary(bin));
                } else {
                    self.compile_expr(value, strings)?;
                }
                self.chunk.emit(Op::SetPropIc { key, ic: ic_set });
            }
            Expr::Index { object, index, .. } => {
                self.compile_expr(object, strings)?;
                self.compile_expr(index, strings)?;
                if let Some(bin) = compound_bin {
                    // Re-evaluate simple index cleanly by duplicating via local temp slots
                    let obj_tmp = self.chunk.local_count;
                    let idx_tmp = self.chunk.local_count + 1;
                    self.chunk.local_count += 2;
                    self.chunk.emit(Op::SetLocal(idx_tmp));
                    self.chunk.emit(Op::Pop);
                    self.chunk.emit(Op::SetLocal(obj_tmp));
                    self.chunk.emit(Op::GetLocal(idx_tmp));
                    self.chunk.emit(Op::GetLocal(obj_tmp));
                    self.chunk.emit(Op::GetLocal(idx_tmp));
                    self.chunk.emit(Op::GetIndex);
                    self.compile_expr(value, strings)?;
                    self.chunk.emit(Op::Binary(bin));
                } else {
                    self.compile_expr(value, strings)?;
                }
                self.chunk.emit(Op::SetIndex);
            }
            _ => return Err(CompileError::InvalidAssignmentTarget),
        }
        Ok(())
    }

    fn compile_call(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        optional: bool,
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));

        // `super(...)` constructor invocation
        if matches!(callee, Expr::Super) {
            for a in args {
                if let CallArg::Expr(e) = a {
                    self.compile_expr(e, strings)?;
                }
            }
            self.chunk.emit(Op::CallSuper(args.len() as u16));
            return Ok(());
        }

        // `super.method(...)` preserves current `this`
        if let Expr::Member { object, prop, .. } = callee
            && matches!(object.as_ref(), Expr::Super)
        {
            let key = strings.intern(prop);
            for a in args {
                if let CallArg::Expr(e) = a {
                    self.compile_expr(e, strings)?;
                }
            }
            self.chunk.emit(Op::CallSuperMethod {
                key,
                argc: args.len() as u16,
            });
            return Ok(());
        }

        // Method call preserves receiver `this`!
        if let Expr::Member {
            object,
            prop,
            optional: member_opt,
        } = callee
            && !matches!(object.as_ref(), Expr::Super)
        {
            let key = strings.intern(prop);
            let ic = self.chunk.alloc_ic();
            self.compile_expr(object, strings)?;
            if *member_opt || optional {
                self.chunk.emit(Op::Dup);
                let is_nullish = self.chunk.emit(Op::JumpIfNullish(0));
                if has_spread {
                    self.compile_spread_args_array(args, strings)?;
                    self.chunk.emit(Op::CallMethodSpread { key, ic });
                } else {
                    for a in args {
                        if let CallArg::Expr(e) = a {
                            self.compile_expr(e, strings)?;
                        }
                    }
                    self.chunk.emit(Op::CallMethod {
                        key,
                        argc: args.len() as u16,
                        ic,
                    });
                }
                let end = self.chunk.emit(Op::Jump(0));
                self.chunk.patch_jump(is_nullish);
                self.chunk.emit(Op::Pop);
                self.chunk.emit(Op::Undefined);
                self.chunk.patch_jump(end);
            } else if has_spread {
                self.compile_spread_args_array(args, strings)?;
                self.chunk.emit(Op::CallMethodSpread { key, ic });
            } else {
                for a in args {
                    if let CallArg::Expr(e) = a {
                        self.compile_expr(e, strings)?;
                    }
                }
                self.chunk.emit(Op::CallMethod {
                    key,
                    argc: args.len() as u16,
                    ic,
                });
            }
            return Ok(());
        }

        // Plain function call
        self.compile_expr(callee, strings)?;
        if optional {
            self.chunk.emit(Op::Dup);
            let is_nullish = self.chunk.emit(Op::JumpIfNullish(0));
            if has_spread {
                self.compile_spread_args_array(args, strings)?;
                self.chunk.emit(Op::CallSpread);
            } else {
                for a in args {
                    if let CallArg::Expr(e) = a {
                        self.compile_expr(e, strings)?;
                    }
                }
                self.chunk.emit(Op::Call(args.len() as u16));
            }
            let end = self.chunk.emit(Op::Jump(0));
            self.chunk.patch_jump(is_nullish);
            self.chunk.emit(Op::Pop);
            self.chunk.emit(Op::Undefined);
            self.chunk.patch_jump(end);
        } else if has_spread {
            self.compile_spread_args_array(args, strings)?;
            self.chunk.emit(Op::CallSpread);
        } else {
            for a in args {
                if let CallArg::Expr(e) = a {
                    self.compile_expr(e, strings)?;
                }
            }
            self.chunk.emit(Op::Call(args.len() as u16));
        }
        Ok(())
    }

    fn compile_spread_args_array(
        &mut self,
        args: &[CallArg],
        strings: &mut StrPool,
    ) -> Result<(), CompileError> {
        self.chunk.emit(Op::NewArray(0));
        for a in args {
            match a {
                CallArg::Expr(e) => {
                    self.compile_expr(e, strings)?;
                    self.chunk.emit(Op::ArrayPush);
                }
                CallArg::Spread(e) => {
                    self.compile_expr(e, strings)?;
                    self.chunk.emit(Op::ArraySpread);
                }
            }
        }
        Ok(())
    }
}

/// Scans nested function/arrow/class bodies to identify variable names that must live in
/// heap-boxed `UpvalueCell`s when declared in the enclosing function.
fn collect_captured_names(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in stmts {
        scan_stmt_for_nested(s, &mut out, false);
    }
    out
}

fn scan_stmt_for_nested(stmt: &Stmt, out: &mut HashSet<String>, in_child: bool) {
    match stmt {
        Stmt::Empty
        | Stmt::Break
        | Stmt::Continue
        | Stmt::Return(None)
        | Stmt::Import { .. }
        | Stmt::ExportNamed(_) => {}
        Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Return(Some(e)) => {
            scan_expr_for_nested(e, out, in_child);
        }
        Stmt::Block(list) => {
            for s in list {
                scan_stmt_for_nested(s, out, in_child);
            }
        }
        Stmt::VarDecl { decls, .. } => {
            for (_, init) in decls {
                if let Some(e) = init {
                    scan_expr_for_nested(e, out, in_child);
                }
            }
        }
        Stmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            scan_expr_for_nested(cond, out, in_child);
            scan_stmt_for_nested(then_branch, out, in_child);
            if let Some(eb) = else_branch {
                scan_stmt_for_nested(eb, out, in_child);
            }
        }
        Stmt::While { cond, body } => {
            scan_expr_for_nested(cond, out, in_child);
            scan_stmt_for_nested(body, out, in_child);
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            if let Some(i) = init {
                scan_stmt_for_nested(i, out, in_child);
            }
            if let Some(c) = cond {
                scan_expr_for_nested(c, out, in_child);
            }
            if let Some(u) = update {
                scan_expr_for_nested(u, out, in_child);
            }
            scan_stmt_for_nested(body, out, in_child);
        }
        Stmt::ForOf { iterable, body, .. } => {
            scan_expr_for_nested(iterable, out, in_child);
            scan_stmt_for_nested(body, out, in_child);
        }
        Stmt::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            for s in body {
                scan_stmt_for_nested(s, out, in_child);
            }
            if let Some(cb) = catch_body {
                for s in cb {
                    scan_stmt_for_nested(s, out, in_child);
                }
            }
            if let Some(fb) = finally_body {
                for s in fb {
                    scan_stmt_for_nested(s, out, in_child);
                }
            }
        }
        Stmt::FunctionDecl { body, .. } => {
            for s in body {
                scan_stmt_for_nested(s, out, true);
            }
        }
        Stmt::ClassDecl {
            super_class,
            constructor,
            methods,
            ..
        } => {
            if let Some(sc) = super_class {
                scan_expr_for_nested(sc, out, in_child);
            }
            if let Some((_, cbody)) = constructor {
                for s in cbody {
                    scan_stmt_for_nested(s, out, true);
                }
            }
            for m in methods {
                for s in &m.body {
                    scan_stmt_for_nested(s, out, true);
                }
            }
        }
        Stmt::ExportDecl(inner) => scan_stmt_for_nested(inner, out, in_child),
        Stmt::ExportDefault(expr) => scan_expr_for_nested(expr, out, in_child),
    }
}

fn collect_declared_names(stmt: &Stmt, out: &mut Vec<(String, String)>) {
    match stmt {
        Stmt::VarDecl { decls, .. } => {
            for (pat, _) in decls {
                collect_pattern_names(pat, out);
            }
        }
        Stmt::FunctionDecl { name, .. } | Stmt::ClassDecl { name, .. } => {
            out.push((name.clone(), name.clone()));
        }
        _ => {}
    }
}

fn collect_pattern_names(pat: &Pattern, out: &mut Vec<(String, String)>) {
    match pat {
        Pattern::Ident(name) => out.push((name.clone(), name.clone())),
        Pattern::Array { elems, rest } => {
            for item in elems.iter().flatten() {
                collect_pattern_names(&item.pat, out);
            }
            if let Some(r) = rest {
                collect_pattern_names(r, out);
            }
        }
        Pattern::Object { props, rest } => {
            for p in props {
                collect_pattern_names(&p.pat, out);
            }
            if let Some(r) = rest {
                out.push((r.clone(), r.clone()));
            }
        }
    }
}

fn scan_expr_for_nested(expr: &Expr, out: &mut HashSet<String>, in_child: bool) {
    match expr {
        Expr::Ident(name) if in_child => {
            out.insert(name.clone());
        }
        Expr::Function { body, .. } => {
            for s in body {
                scan_stmt_for_nested(s, out, true);
            }
        }
        Expr::Template { exprs, .. } => {
            for e in exprs {
                scan_expr_for_nested(e, out, in_child);
            }
        }
        Expr::Array(elems) => {
            for el in elems {
                match el {
                    ArrayElem::Expr(e) | ArrayElem::Spread(e) => {
                        scan_expr_for_nested(e, out, in_child);
                    }
                }
            }
        }
        Expr::Object(entries) => {
            for en in entries {
                match en {
                    ObjEntry::Prop { key, value } => {
                        if let ObjKey::Computed(k) = key {
                            scan_expr_for_nested(k, out, in_child);
                        }
                        scan_expr_for_nested(value, out, in_child);
                    }
                    ObjEntry::Spread(e) => scan_expr_for_nested(e, out, in_child),
                }
            }
        }
        Expr::Unary { arg, .. }
        | Expr::Delete(arg)
        | Expr::Await(arg)
        | Expr::Update { target: arg, .. } => {
            scan_expr_for_nested(arg, out, in_child);
        }
        Expr::Binary { left, right, .. }
        | Expr::Logical { left, right, .. }
        | Expr::Assign {
            target: left,
            value: right,
            ..
        } => {
            scan_expr_for_nested(left, out, in_child);
            scan_expr_for_nested(right, out, in_child);
        }
        Expr::Cond {
            test,
            consequent,
            alternate,
        } => {
            scan_expr_for_nested(test, out, in_child);
            scan_expr_for_nested(consequent, out, in_child);
            scan_expr_for_nested(alternate, out, in_child);
        }
        Expr::Member { object, .. } => scan_expr_for_nested(object, out, in_child),
        Expr::Index { object, index, .. } => {
            scan_expr_for_nested(object, out, in_child);
            scan_expr_for_nested(index, out, in_child);
        }
        Expr::Call { callee, args, .. } | Expr::New { callee, args } => {
            scan_expr_for_nested(callee, out, in_child);
            for a in args {
                match a {
                    CallArg::Expr(e) | CallArg::Spread(e) => {
                        scan_expr_for_nested(e, out, in_child);
                    }
                }
            }
        }
        _ => {}
    }
}
