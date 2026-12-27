//! Canvas 2D (`CanvasRenderingContext2D`), `OffscreenCanvas`, `ImageData`, `CanvasGradient`,
//! PNG `toDataURL`/`toBlob`, and DOM `<canvas>` surface bridge to `velo-paint`.

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    def_global_host_ctor, def_host_fn, get_prop_str, get_prop_val, set_prop_str, set_prop_val,
};
use crate::webgl::{WebGlContextState, install_webgl_context_methods};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use velo_dom::NodeId;
use velo_js::event_loop::{new_pending_promise, resolve_promise};
use velo_js::heap::{ObjectPayload, TypedArrayKind};
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_style::{Rgba, parse_color};

/// Start canvas surface IDs well above video surface IDs to prevent collisions in `VideoSurfaceRegistry`.
const CANVAS_SURFACE_ID_BASE: u64 = 1_000_000;

/// Updated `<canvas>` RGBA surface ready for dirty-rect upload into `velo-paint`.
#[derive(Debug, Clone)]
pub struct DirtyCanvasSurface {
    pub node_id: NodeId,
    pub surface_id: u64,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Shared pixel buffer for a `<canvas>` or `OffscreenCanvas`.
pub struct CanvasSurface {
    pub surface_id: u64,
    pub node_id: Option<NodeId>,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub frame_seq: u64,
    pub dirty: bool,
}

impl CanvasSurface {
    #[must_use]
    pub fn new(surface_id: u64, node_id: Option<NodeId>, width: u32, height: u32) -> Self {
        let clamped_w = width.clamp(1, 4096);
        let clamped_h = height.clamp(1, 4096);
        Self {
            surface_id,
            node_id,
            width: clamped_w,
            height: clamped_h,
            pixels: vec![0_u8; (clamped_w as usize) * (clamped_h as usize) * 4],
            frame_seq: 0,
            dirty: false,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let clamped_w = width.clamp(1, 4096);
        let clamped_h = height.clamp(1, 4096);
        self.width = clamped_w;
        self.height = clamped_h;
        self.pixels = vec![0_u8; (clamped_w as usize) * (clamped_h as usize) * 4];
        self.mark_dirty();
    }

    pub fn mark_dirty(&mut self) {
        self.frame_seq = self.frame_seq.wrapping_add(1).max(1);
        self.dirty = true;
    }

    pub fn blend_pixel(&mut self, px: i32, py: i32, src: [u8; 4]) {
        if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
            return;
        }
        let idx = (py as usize * self.width as usize + px as usize) * 4;
        if idx + 3 >= self.pixels.len() {
            return;
        }
        let sa = f32::from(src[3]) / 255.0;
        if sa <= 0.0 {
            return;
        }
        if sa >= 0.999 {
            self.pixels[idx..idx + 4].copy_from_slice(&src);
            return;
        }
        let da = f32::from(self.pixels[idx + 3]) / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            self.pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            return;
        }
        for chan in 0..3 {
            let sc = f32::from(src[chan]);
            let dc = f32::from(self.pixels[idx + chan]);
            let blended = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            self.pixels[idx + chan] = blended.clamp(0.0, 255.0).round() as u8;
        }
        self.pixels[idx + 3] = (out_a * 255.0).clamp(0.0, 255.0).round() as u8;
    }

    pub fn set_pixel_raw(&mut self, px: i32, py: i32, rgba: [u8; 4]) {
        if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
            return;
        }
        let idx = (py as usize * self.width as usize + px as usize) * 4;
        if idx + 3 < self.pixels.len() {
            self.pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }

    #[must_use]
    pub fn encode_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, self.width, self.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = enc.write_header() {
            let _ = writer.write_image_data(&self.pixels);
        }
        out
    }
}

#[derive(Debug, Clone)]
pub enum GradientKind {
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    },
}

#[derive(Debug, Clone)]
pub struct CanvasGradientData {
    pub kind: GradientKind,
    pub stops: Vec<(f64, Rgba)>,
}

impl CanvasGradientData {
    #[must_use]
    pub fn sample(&self, px: f64, py: f64) -> Rgba {
        if self.stops.is_empty() {
            return Rgba::BLACK;
        }
        let param = match self.kind {
            GradientKind::Linear { x0, y0, x1, y1 } => {
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len_sq = dx * dx + dy * dy;
                if len_sq <= 1e-9 {
                    0.0
                } else {
                    ((px - x0) * dx + (py - y0) * dy) / len_sq
                }
            }
            GradientKind::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            } => {
                let cx = f64::midpoint(x0, x1);
                let cy = f64::midpoint(y0, y1);
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                let denom = (r1 - r0).abs().max(1e-6);
                (dist - r0) / denom
            }
        }
        .clamp(0.0, 1.0);

        let mut sorted = self.stops.clone();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        if param <= sorted[0].0 {
            return sorted[0].1;
        }
        for pair in sorted.windows(2) {
            let (t0, c0) = pair[0];
            let (t1, c1) = pair[1];
            if param <= t1 {
                let frac = if (t1 - t0).abs() < 1e-9 {
                    0.0
                } else {
                    ((param - t0) / (t1 - t0)).clamp(0.0, 1.0)
                };
                return Rgba::new(
                    lerp_u8(c0.r, c1.r, frac),
                    lerp_u8(c0.g, c1.g, frac),
                    lerp_u8(c0.b, c1.b, frac),
                    lerp_u8(c0.a, c1.a, frac),
                );
            }
        }
        sorted.last().map_or(Rgba::BLACK, |s| s.1)
    }
}

fn lerp_u8(a: u8, b: u8, frac: f64) -> u8 {
    (f64::from(a) + (f64::from(b) - f64::from(a)) * frac)
        .clamp(0.0, 255.0)
        .round() as u8
}

#[derive(Debug, Clone)]
enum PaintStyle {
    Color(Rgba),
    Gradient(i32),
}

/// 2D affine matrix `[a, b, c, d, e, f]`: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy)]
struct Affine2D([f64; 6]);

impl Affine2D {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn multiply(self, rhs: Self) -> Self {
        let [a1, b1, c1, d1, e1, f1] = self.0;
        let [a2, b2, c2, d2, e2, f2] = rhs.0;
        Self([
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        ])
    }

    fn map_point(self, px: f64, py: f64) -> (f64, f64) {
        let [ma, mb, mc, md, me, mf] = self.0;
        (ma * px + mc * py + me, mb * px + md * py + mf)
    }
}

#[derive(Debug, Clone)]
struct Ctx2dSavedState {
    transform: Affine2D,
    fill_style: PaintStyle,
    stroke_style: PaintStyle,
    line_width: f64,
    global_alpha: f64,
    font_px: f64,
}

impl Default for Ctx2dSavedState {
    fn default() -> Self {
        Self {
            transform: Affine2D::IDENTITY,
            fill_style: PaintStyle::Color(Rgba::BLACK),
            stroke_style: PaintStyle::Color(Rgba::BLACK),
            line_width: 1.0,
            global_alpha: 1.0,
            font_px: 12.0,
        }
    }
}

struct Ctx2dState {
    surface_id: i32,
    current: Ctx2dSavedState,
    stack: Vec<Ctx2dSavedState>,
    subpaths: Vec<Vec<(f64, f64)>>,
}

impl Ctx2dState {
    fn new(surface_id: i32) -> Self {
        Self {
            surface_id,
            current: Ctx2dSavedState::default(),
            stack: Vec::new(),
            subpaths: Vec::new(),
        }
    }
}

/// Host manager for all `<canvas>`, `OffscreenCanvas`, `CanvasRenderingContext2D`,
/// `WebGLRenderingContext`, and `CanvasGradient` instances in a realm.
pub struct CanvasHostHub {
    next_id: i32,
    next_surface_handle: u64,
    pub surfaces: HashMap<i32, CanvasSurface>,
    node_to_surface: HashMap<NodeId, i32>,
    ctx2d: HashMap<i32, Ctx2dState>,
    pub webgl: HashMap<i32, WebGlContextState>,
    gradients: HashMap<i32, CanvasGradientData>,
    ctx2d_proto: ObjId,
    webgl_proto: ObjId,
    gradient_proto: ObjId,
    offscreen_proto: ObjId,
    dom_ctx_objs: HashMap<(i32, &'static str), ObjId>,
}

impl CanvasHostHub {
    fn alloc_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        roots.push(self.ctx2d_proto);
        roots.push(self.webgl_proto);
        roots.push(self.gradient_proto);
        roots.push(self.offscreen_proto);
        roots.extend(self.dom_ctx_objs.values().copied());
    }

    pub fn ensure_dom_canvas(&mut self, vm: &Vm, nid: NodeId) -> i32 {
        if let Some(&sid) = self.node_to_surface.get(&nid) {
            return sid;
        }
        let (width, height) = vm.dom.as_ref().map_or((300, 150), |d| {
            let attr_w = d
                .doc
                .get_attribute(nid, "width")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(300);
            let attr_h = d
                .doc
                .get_attribute(nid, "height")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(150);
            (attr_w, attr_h)
        });
        let sid = self.alloc_id();
        self.next_surface_handle += 1;
        let handle_id = CANVAS_SURFACE_ID_BASE + self.next_surface_handle;
        self.surfaces
            .insert(sid, CanvasSurface::new(handle_id, Some(nid), width, height));
        self.node_to_surface.insert(nid, sid);
        sid
    }

    pub fn create_offscreen_surface(&mut self, width: u32, height: u32) -> i32 {
        let sid = self.alloc_id();
        self.next_surface_handle += 1;
        let handle_id = CANVAS_SURFACE_ID_BASE + self.next_surface_handle;
        self.surfaces
            .insert(sid, CanvasSurface::new(handle_id, None, width, height));
        sid
    }

    /// Drains all `<canvas>` DOM elements whose pixel buffers changed since last paint.
    #[must_use]
    pub fn take_dirty_surfaces(&mut self) -> Vec<DirtyCanvasSurface> {
        let mut out = Vec::new();
        for surface in self.surfaces.values_mut() {
            if surface.dirty
                && let Some(nid) = surface.node_id
            {
                surface.dirty = false;
                out.push(DirtyCanvasSurface {
                    node_id: nid,
                    surface_id: surface.surface_id,
                    frame_seq: surface.frame_seq,
                    width: surface.width,
                    height: surface.height,
                    rgba: surface.pixels.clone(),
                });
            }
        }
        out
    }

    fn resolve_paint_color(&self, style: &PaintStyle, alpha: f64, px: f64, py: f64) -> [u8; 4] {
        let base = match style {
            PaintStyle::Color(rgba) => *rgba,
            PaintStyle::Gradient(gid) => self
                .gradients
                .get(gid)
                .map_or(Rgba::BLACK, |g| g.sample(px, py)),
        };
        let eff_a = (f64::from(base.a) * alpha.clamp(0.0, 1.0))
            .clamp(0.0, 255.0)
            .round() as u8;
        [base.r, base.g, base.b, eff_a]
    }
}

/// Installs `OffscreenCanvas`, `ImageData`, `CanvasRenderingContext2D`, `WebGLRenderingContext`,
/// `WebGL2RenderingContext`, and `<canvas>` DOM hooks onto `vm`.
pub fn install_canvas_and_webgl(vm: &mut Vm) -> Rc<RefCell<CanvasHostHub>> {
    let ctx2d_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let webgl_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let gradient_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let offscreen_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    let hub = Rc::new(RefCell::new(CanvasHostHub {
        next_id: 0,
        next_surface_handle: 0,
        surfaces: HashMap::new(),
        node_to_surface: HashMap::new(),
        ctx2d: HashMap::new(),
        webgl: HashMap::new(),
        gradients: HashMap::new(),
        ctx2d_proto,
        webgl_proto,
        gradient_proto,
        offscreen_proto,
        dom_ctx_objs: HashMap::new(),
    }));

    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    install_gradient_methods(vm, gradient_proto, &hub);
    install_ctx2d_methods(vm, ctx2d_proto, &hub);
    install_webgl_context_methods(vm, webgl_proto, &hub);
    install_offscreen_canvas_and_imagedata(vm, offscreen_proto, &hub);
    install_dom_canvas_hooks(vm, &hub);

    // Expose interface constructors
    let _ = def_global_host_ctor(
        vm,
        "CanvasRenderingContext2D",
        ctx2d_proto,
        vec![ctx2d_proto],
        Rc::new(|_vm, _this, _args| Err(VmError::TypeError(String::from("Illegal constructor")))),
    );
    let _ = def_global_host_ctor(
        vm,
        "WebGLRenderingContext",
        webgl_proto,
        vec![webgl_proto],
        Rc::new(|_vm, _this, _args| Err(VmError::TypeError(String::from("Illegal constructor")))),
    );
    let _ = def_global_host_ctor(
        vm,
        "WebGL2RenderingContext",
        webgl_proto,
        vec![webgl_proto],
        Rc::new(|_vm, _this, _args| Err(VmError::TypeError(String::from("Illegal constructor")))),
    );

    hub
}

fn install_gradient_methods(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<CanvasHostHub>>) {
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "addColorStop",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(gid) = get_prop_val(vm, oid, "__velo_grad_id").and_then(JsVal::as_i32) else {
                return Ok(JsVal::UNDEFINED);
            };
            let offset = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)))
                .clamp(0.0, 1.0);
            let color_str = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let color = parse_color(&color_str, None).unwrap_or(Rgba::BLACK);
            if let Some(grad) = h.borrow_mut().gradients.get_mut(&gid) {
                grad.stops.push((offset, color));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn sync_ctx2d_props_from_js(vm: &mut Vm, ctx_obj: ObjId, state: &mut Ctx2dState) {
    if let Some(fill_v) = get_prop_val(vm, ctx_obj, "fillStyle") {
        if let Some(oid) = fill_v.as_obj()
            && let Some(gid) = get_prop_val(vm, oid, "__velo_grad_id").and_then(JsVal::as_i32)
        {
            state.current.fill_style = PaintStyle::Gradient(gid);
        } else if let Some(col_str) = fill_v.as_str().map(|s| vm.heap.strings.get(s).to_owned())
            && let Some(rgba) = parse_color(&col_str, None)
        {
            state.current.fill_style = PaintStyle::Color(rgba);
        }
    }
    if let Some(stroke_v) = get_prop_val(vm, ctx_obj, "strokeStyle") {
        if let Some(oid) = stroke_v.as_obj()
            && let Some(gid) = get_prop_val(vm, oid, "__velo_grad_id").and_then(JsVal::as_i32)
        {
            state.current.stroke_style = PaintStyle::Gradient(gid);
        } else if let Some(col_str) = stroke_v.as_str().map(|s| vm.heap.strings.get(s).to_owned())
            && let Some(rgba) = parse_color(&col_str, None)
        {
            state.current.stroke_style = PaintStyle::Color(rgba);
        }
    }
    if let Some(lw) = get_prop_val(vm, ctx_obj, "lineWidth") {
        let width = vm.to_number(lw);
        if width.is_finite() && width > 0.0 {
            state.current.line_width = width;
        }
    }
    if let Some(ga) = get_prop_val(vm, ctx_obj, "globalAlpha") {
        let alpha = vm.to_number(ga);
        if alpha.is_finite() {
            state.current.global_alpha = alpha.clamp(0.0, 1.0);
        }
    }
    if let Some(font_s) = get_prop_str(vm, ctx_obj, "font") {
        for tok in font_s.split_ascii_whitespace() {
            if let Some(px_str) = tok.strip_suffix("px")
                && let Ok(px) = px_str.parse::<f64>()
                && px > 0.0
            {
                state.current.font_px = px;
                break;
            }
        }
    }
}

fn get_ctx2d_id(vm: &mut Vm, this: JsVal) -> Option<(ObjId, i32)> {
    let oid = this.as_obj()?;
    let cid = get_prop_val(vm, oid, "__velo_ctx2d_id").and_then(JsVal::as_i32)?;
    Some((oid, cid))
}

fn install_ctx2d_methods(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<CanvasHostHub>>) {
    // save / restore
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "save",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mut st = h.borrow_mut();
            if let Some(ctx) = st.ctx2d.get_mut(&cid) {
                sync_ctx2d_props_from_js(vm, oid, ctx);
                ctx.stack.push(ctx.current.clone());
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "restore",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let restored = {
                let mut st = h.borrow_mut();
                st.ctx2d.get_mut(&cid).and_then(|ctx| {
                    let prev = ctx.stack.pop()?;
                    ctx.current = prev.clone();
                    Some(prev)
                })
            };
            if let Some(prev) = restored {
                set_prop_val(vm, oid, "lineWidth", JsVal::from_f64(prev.line_width));
                set_prop_val(vm, oid, "globalAlpha", JsVal::from_f64(prev.global_alpha));
                if let PaintStyle::Color(col) = prev.fill_style {
                    let css = format!(
                        "rgba({},{},{},{:.3})",
                        col.r,
                        col.g,
                        col.b,
                        f32::from(col.a) / 255.0
                    );
                    set_prop_str(vm, oid, "fillStyle", &css);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // translate / rotate / scale / setTransform / resetTransform
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "translate",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let tx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let ty = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                ctx.current.transform = ctx
                    .current
                    .transform
                    .multiply(Affine2D([1.0, 0.0, 0.0, 1.0, tx, ty]));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "rotate",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let rad = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let (sn, cs) = rad.sin_cos();
            if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                ctx.current.transform = ctx
                    .current
                    .transform
                    .multiply(Affine2D([cs, sn, -sn, cs, 0.0, 0.0]));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "scale",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let sx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(1)));
            let sy = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1)));
            if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                ctx.current.transform = ctx
                    .current
                    .transform
                    .multiply(Affine2D([sx, 0.0, 0.0, sy, 0.0, 0.0]));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "resetTransform",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                ctx.current.transform = Affine2D::IDENTITY;
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // Gradients
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createLinearGradient",
        vec![],
        Rc::new(move |vm, _this, args| {
            let x0 = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let y0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let x1 = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let y1 = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
            let (gid, gproto) = {
                let mut st = h.borrow_mut();
                let gid = st.alloc_id();
                st.gradients.insert(
                    gid,
                    CanvasGradientData {
                        kind: GradientKind::Linear { x0, y0, x1, y1 },
                        stops: Vec::new(),
                    },
                );
                (gid, st.gradient_proto)
            };
            let obj = vm.heap.alloc_plain(Some(gproto));
            set_prop_val(vm, obj, "__velo_grad_id", JsVal::from_i32(gid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createRadialGradient",
        vec![],
        Rc::new(move |vm, _this, args| {
            let x0 = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let y0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let r0 = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let x1 = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
            let y1 = vm.to_number(args.get(4).copied().unwrap_or(JsVal::from_i32(0)));
            let r1 = vm.to_number(args.get(5).copied().unwrap_or(JsVal::from_i32(1)));
            let (gid, gproto) = {
                let mut st = h.borrow_mut();
                let gid = st.alloc_id();
                st.gradients.insert(
                    gid,
                    CanvasGradientData {
                        kind: GradientKind::Radial {
                            x0,
                            y0,
                            r0,
                            x1,
                            y1,
                            r1,
                        },
                        stops: Vec::new(),
                    },
                );
                (gid, st.gradient_proto)
            };
            let obj = vm.heap.alloc_plain(Some(gproto));
            set_prop_val(vm, obj, "__velo_grad_id", JsVal::from_i32(gid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    // Path operations: beginPath / moveTo / lineTo / rect / arc / closePath / fill / stroke
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "beginPath",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this)
                && let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid)
            {
                ctx.subpaths.clear();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "moveTo",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this) {
                let px = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                let py = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
                if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                    let pt = ctx.current.transform.map_point(px, py);
                    ctx.subpaths.push(vec![pt]);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "lineTo",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this) {
                let px = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                let py = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
                if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                    let pt = ctx.current.transform.map_point(px, py);
                    if let Some(last) = ctx.subpaths.last_mut() {
                        last.push(pt);
                    } else {
                        ctx.subpaths.push(vec![pt]);
                    }
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "rect",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this) {
                let rx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                let ry = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
                let rw = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
                let rh = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
                if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                    let tf = ctx.current.transform;
                    ctx.subpaths.push(vec![
                        tf.map_point(rx, ry),
                        tf.map_point(rx + rw, ry),
                        tf.map_point(rx + rw, ry + rh),
                        tf.map_point(rx, ry + rh),
                        tf.map_point(rx, ry),
                    ]);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "arc",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this) {
                let cx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                let cy = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
                let radius = vm
                    .to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)))
                    .max(0.0);
                let start = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
                let mut end = vm.to_number(args.get(4).copied().unwrap_or(JsVal::from_i32(0)));
                let ccw = args.get(5).copied().is_some_and(|v| vm.is_truthy(v));
                if ccw && end > start {
                    end -= std::f64::consts::TAU;
                } else if !ccw && end < start {
                    end += std::f64::consts::TAU;
                }
                let steps = 32usize;
                if let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid) {
                    let tf = ctx.current.transform;
                    let mut pts = Vec::with_capacity(steps + 1);
                    for idx in 0..=steps {
                        let frac = idx as f64 / steps as f64;
                        let ang = start + (end - start) * frac;
                        pts.push(tf.map_point(cx + radius * ang.cos(), cy + radius * ang.sin()));
                    }
                    if let Some(last) = ctx.subpaths.last_mut() {
                        last.extend(pts);
                    } else {
                        ctx.subpaths.push(pts);
                    }
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "closePath",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some((_, cid)) = get_ctx2d_id(vm, this)
                && let Some(ctx) = h.borrow_mut().ctx2d.get_mut(&cid)
                && let Some(last) = ctx.subpaths.last_mut()
                && let Some(&first) = last.first()
            {
                last.push(first);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "fill",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mut st = h.borrow_mut();
            let (sid, style, alpha, subpaths) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.fill_style.clone(),
                    ctx.current.global_alpha,
                    ctx.subpaths.clone(),
                )
            };
            let grads = st.gradients.clone();
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                for poly in &subpaths {
                    fill_polygon(surf, poly, &style, &grads, alpha);
                }
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "stroke",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mut st = h.borrow_mut();
            let (sid, style, alpha, line_w, subpaths) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.stroke_style.clone(),
                    ctx.current.global_alpha,
                    ctx.current.line_width,
                    ctx.subpaths.clone(),
                )
            };
            let grads = st.gradients.clone();
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                for poly in &subpaths {
                    for seg in poly.windows(2) {
                        stroke_segment(surf, seg[0], seg[1], line_w, &style, &grads, alpha);
                    }
                }
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // Rect operations: fillRect / strokeRect / clearRect
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "fillRect",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let rx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let ry = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let rw = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let rh = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
            let mut st = h.borrow_mut();
            let (sid, tf, style, alpha) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.transform,
                    ctx.current.fill_style.clone(),
                    ctx.current.global_alpha,
                )
            };
            let grads = st.gradients.clone();
            let poly = [
                tf.map_point(rx, ry),
                tf.map_point(rx + rw, ry),
                tf.map_point(rx + rw, ry + rh),
                tf.map_point(rx, ry + rh),
            ];
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                fill_polygon(surf, &poly, &style, &grads, alpha);
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "strokeRect",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let rx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let ry = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let rw = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let rh = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
            let mut st = h.borrow_mut();
            let (sid, tf, style, alpha, lw) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.transform,
                    ctx.current.stroke_style.clone(),
                    ctx.current.global_alpha,
                    ctx.current.line_width,
                )
            };
            let grads = st.gradients.clone();
            let pts = [
                tf.map_point(rx, ry),
                tf.map_point(rx + rw, ry),
                tf.map_point(rx + rw, ry + rh),
                tf.map_point(rx, ry + rh),
                tf.map_point(rx, ry),
            ];
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                for seg in pts.windows(2) {
                    stroke_segment(surf, seg[0], seg[1], lw, &style, &grads, alpha);
                }
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "clearRect",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let rx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
            let ry = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let rw = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let rh = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)));
            let mut st = h.borrow_mut();
            let Some((sid, tf)) = st
                .ctx2d
                .get(&cid)
                .map(|c| (c.surface_id, c.current.transform))
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let (p0x, p0y) = tf.map_point(rx, ry);
            let (p1x, p1y) = tf.map_point(rx + rw, ry + rh);
            let x0 = p0x.min(p1x).floor() as i32;
            let y0 = p0y.min(p1y).floor() as i32;
            let x1 = p0x.max(p1x).ceil() as i32;
            let y1 = p0y.max(p1y).ceil() as i32;
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                for py in y0..y1 {
                    for px in x0..x1 {
                        surf.set_pixel_raw(px, py, [0, 0, 0, 0]);
                    }
                }
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // Text drawing: fillText / strokeText / measureText
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "fillText",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let text = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let tx = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let ty = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let mut st = h.borrow_mut();
            let (sid, tf, style, alpha, font_px) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.transform,
                    ctx.current.fill_style.clone(),
                    ctx.current.global_alpha,
                    ctx.current.font_px,
                )
            };
            let (gx, gy) = tf.map_point(tx, ty);
            let col = st.resolve_paint_color(&style, alpha, gx, gy);
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                draw_bitmap_text(surf, &text, gx, gy, font_px, col);
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "strokeText",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((oid, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let text = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let tx = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)));
            let ty = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)));
            let mut st = h.borrow_mut();
            let (sid, tf, style, alpha, font_px) = {
                let Some(ctx) = st.ctx2d.get_mut(&cid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                sync_ctx2d_props_from_js(vm, oid, ctx);
                (
                    ctx.surface_id,
                    ctx.current.transform,
                    ctx.current.stroke_style.clone(),
                    ctx.current.global_alpha,
                    ctx.current.font_px,
                )
            };
            let (gx, gy) = tf.map_point(tx, ty);
            let col = st.resolve_paint_color(&style, alpha, gx, gy);
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                draw_bitmap_text(surf, &text, gx, gy, font_px, col);
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "measureText",
        vec![],
        Rc::new(move |vm, this, args| {
            let text = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let font_px = get_ctx2d_id(vm, this)
                .and_then(|(_, cid)| h.borrow().ctx2d.get(&cid).map(|c| c.current.font_px))
                .unwrap_or(12.0);
            let metrics = vm.heap.alloc_plain(Some(vm.object_proto));
            let width = (text.chars().count() as f64) * font_px * 0.6;
            set_prop_val(vm, metrics, "width", JsVal::from_f64(width));
            Ok(JsVal::from_obj(metrics))
        }),
    );

    // drawImage(source, dx, dy[, dw, dh])
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "drawImage",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(src_obj) = args.first().copied().and_then(JsVal::as_obj) else {
                return Ok(JsVal::UNDEFINED);
            };
            let src_pixels: Option<(u32, u32, Vec<u8>)> = {
                let st = h.borrow();
                if let Some(src_sid) =
                    get_prop_val(vm, src_obj, "__velo_canvas_sid").and_then(JsVal::as_i32)
                {
                    st.surfaces
                        .get(&src_sid)
                        .map(|s| (s.width, s.height, s.pixels.clone()))
                } else if let Some(ObjectPayload::DomNode(nid)) =
                    vm.heap.get(src_obj).map(|o| &o.payload)
                {
                    st.node_to_surface
                        .get(nid)
                        .and_then(|sid| st.surfaces.get(sid))
                        .map(|s| (s.width, s.height, s.pixels.clone()))
                } else {
                    None
                }
            };
            let Some((sw, sh, sbuf)) = src_pixels else {
                return Ok(JsVal::UNDEFINED);
            };
            let (sx, sy, s_rect_w, s_rect_h, dx, dy, dw, dh) = if args.len() >= 9 {
                (
                    vm.to_number(args[1]),
                    vm.to_number(args[2]),
                    vm.to_number(args[3]),
                    vm.to_number(args[4]),
                    vm.to_number(args[5]),
                    vm.to_number(args[6]),
                    vm.to_number(args[7]),
                    vm.to_number(args[8]),
                )
            } else if args.len() >= 5 {
                (
                    0.0,
                    0.0,
                    f64::from(sw),
                    f64::from(sh),
                    vm.to_number(args[1]),
                    vm.to_number(args[2]),
                    vm.to_number(args[3]),
                    vm.to_number(args[4]),
                )
            } else {
                (
                    0.0,
                    0.0,
                    f64::from(sw),
                    f64::from(sh),
                    vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))),
                    vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))),
                    f64::from(sw),
                    f64::from(sh),
                )
            };
            if dw <= 0.0 || dh <= 0.0 || sw == 0 || sh == 0 {
                return Ok(JsVal::UNDEFINED);
            }
            let mut st = h.borrow_mut();
            let Some((dst_sid, tf, alpha)) = st
                .ctx2d
                .get(&cid)
                .map(|c| (c.surface_id, c.current.transform, c.current.global_alpha))
            else {
                return Ok(JsVal::UNDEFINED);
            };
            if let Some(dst) = st.surfaces.get_mut(&dst_sid) {
                let steps_x = dw.ceil().max(1.0) as i32;
                let steps_y = dh.ceil().max(1.0) as i32;
                for iy in 0..steps_y {
                    for ix in 0..steps_x {
                        let u = (f64::from(ix) + 0.5) / dw;
                        let v = (f64::from(iy) + 0.5) / dh;
                        let src_x = ((sx + u * s_rect_w).floor() as i32).clamp(0, sw as i32 - 1);
                        let src_y = ((sy + v * s_rect_h).floor() as i32).clamp(0, sh as i32 - 1);
                        let sidx = (src_y as usize * sw as usize + src_x as usize) * 4;
                        let mut rgba = [sbuf[sidx], sbuf[sidx + 1], sbuf[sidx + 2], sbuf[sidx + 3]];
                        rgba[3] = (f64::from(rgba[3]) * alpha).clamp(0.0, 255.0).round() as u8;
                        let (tx, ty) = tf.map_point(dx + f64::from(ix), dy + f64::from(iy));
                        dst.blend_pixel(tx.floor() as i32, ty.floor() as i32, rgba);
                    }
                }
                dst.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // createImageData / getImageData / putImageData
    def_host_fn(
        vm,
        proto,
        "createImageData",
        vec![],
        Rc::new(|vm, _this, args| {
            let width = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4096.0) as u32;
            let height = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4096.0) as u32;
            let bytes = vec![0_u8; (width as usize) * (height as usize) * 4];
            Ok(JsVal::from_obj(alloc_image_data(vm, width, height, bytes)))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getImageData",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Err(VmError::TypeError(String::from("invalid 2D context")));
            };
            let sx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let sy = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let sw = vm
                .to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4096.0) as u32;
            let sh = vm
                .to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4096.0) as u32;
            let bytes = {
                let st = h.borrow();
                let sid =
                    st.ctx2d.get(&cid).map(|c| c.surface_id).ok_or_else(|| {
                        VmError::TypeError(String::from("missing canvas surface"))
                    })?;
                let surf = st
                    .surfaces
                    .get(&sid)
                    .ok_or_else(|| VmError::TypeError(String::from("missing canvas surface")))?;
                let mut out = vec![0_u8; (sw as usize) * (sh as usize) * 4];
                for dy in 0..sh {
                    for dx in 0..sw {
                        let px = sx + dx as i32;
                        let py = sy + dy as i32;
                        if px >= 0 && py >= 0 && px < surf.width as i32 && py < surf.height as i32 {
                            let sidx = (py as usize * surf.width as usize + px as usize) * 4;
                            let didx = (dy as usize * sw as usize + dx as usize) * 4;
                            out[didx..didx + 4].copy_from_slice(&surf.pixels[sidx..sidx + 4]);
                        }
                    }
                }
                out
            };
            Ok(JsVal::from_obj(alloc_image_data(vm, sw, sh, bytes)))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "putImageData",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some((_, cid)) = get_ctx2d_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(img_obj) = args.first().copied().and_then(JsVal::as_obj) else {
                return Ok(JsVal::UNDEFINED);
            };
            let dx = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let dy = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let iw =
                get_prop_val(vm, img_obj, "width").map_or(0, |v| vm.to_number(v).max(0.0) as u32);
            let ih =
                get_prop_val(vm, img_obj, "height").map_or(0, |v| vm.to_number(v).max(0.0) as u32);
            let data_val = get_prop_val(vm, img_obj, "data").unwrap_or(JsVal::UNDEFINED);
            let raw = crate::helpers::extract_bytes(vm, data_val).unwrap_or_default();
            let mut st = h.borrow_mut();
            let Some(sid) = st.ctx2d.get(&cid).map(|c| c.surface_id) else {
                return Ok(JsVal::UNDEFINED);
            };
            if let Some(surf) = st.surfaces.get_mut(&sid) {
                for py in 0..ih {
                    for px in 0..iw {
                        let sidx = (py as usize * iw as usize + px as usize) * 4;
                        if sidx + 3 < raw.len() {
                            surf.set_pixel_raw(
                                dx + px as i32,
                                dy + py as i32,
                                [raw[sidx], raw[sidx + 1], raw[sidx + 2], raw[sidx + 3]],
                            );
                        }
                    }
                }
                surf.mark_dirty();
            }
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn alloc_image_data(vm: &mut Vm, width: u32, height: u32, bytes: Vec<u8>) -> ObjId {
    let len = bytes.len();
    let ab = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::ArrayBuffer(bytes),
    );
    let clamped = vm.heap.alloc(
        Some(vm.typedarray_proto),
        ObjectPayload::TypedArray {
            kind: TypedArrayKind::Uint8Clamped,
            buffer: ab,
            byte_offset: 0,
            length: len,
        },
    );
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "width", JsVal::from_i32(width as i32));
    set_prop_val(vm, obj, "height", JsVal::from_i32(height as i32));
    set_prop_val(vm, obj, "data", JsVal::from_obj(clamped));
    obj
}

fn create_context_for_surface(
    vm: &mut Vm,
    hub: &Rc<RefCell<CanvasHostHub>>,
    sid: i32,
    canvas_obj: Option<ObjId>,
    kind: &str,
) -> JsVal {
    let norm = kind.trim().to_ascii_lowercase();
    let canonical: &'static str = match norm.as_str() {
        "2d" => "2d",
        "webgl" | "experimental-webgl" => "webgl",
        "webgl2" => "webgl2",
        _ => return JsVal::NULL,
    };

    if let Some(&existing) = hub.borrow().dom_ctx_objs.get(&(sid, canonical)) {
        return JsVal::from_obj(existing);
    }

    if canonical == "2d" {
        let (cid, proto) = {
            let mut st = hub.borrow_mut();
            let cid = st.alloc_id();
            st.ctx2d.insert(cid, Ctx2dState::new(sid));
            (cid, st.ctx2d_proto)
        };
        let obj = vm.heap.alloc_plain(Some(proto));
        set_prop_val(vm, obj, "__velo_ctx2d_id", JsVal::from_i32(cid));
        if let Some(c_obj) = canvas_obj {
            set_prop_val(vm, obj, "canvas", JsVal::from_obj(c_obj));
        }
        set_prop_str(vm, obj, "fillStyle", "#000000");
        set_prop_str(vm, obj, "strokeStyle", "#000000");
        set_prop_val(vm, obj, "lineWidth", JsVal::from_f64(1.0));
        set_prop_val(vm, obj, "globalAlpha", JsVal::from_f64(1.0));
        set_prop_str(vm, obj, "font", "12px sans-serif");
        hub.borrow_mut().dom_ctx_objs.insert((sid, canonical), obj);
        JsVal::from_obj(obj)
    } else {
        let is_webgl2 = canonical == "webgl2";
        let (gid, proto, width, height) = {
            let mut st = hub.borrow_mut();
            let (width, height) = st
                .surfaces
                .get(&sid)
                .map_or((300, 150), |s| (s.width, s.height));
            let gid = st.alloc_id();
            st.webgl
                .insert(gid, WebGlContextState::new(sid, width, height, is_webgl2));
            (gid, st.webgl_proto, width, height)
        };
        let obj = vm.heap.alloc_plain(Some(proto));
        set_prop_val(vm, obj, "__velo_gl_id", JsVal::from_i32(gid));
        set_prop_val(vm, obj, "drawingBufferWidth", JsVal::from_i32(width as i32));
        set_prop_val(
            vm,
            obj,
            "drawingBufferHeight",
            JsVal::from_i32(height as i32),
        );
        if let Some(c_obj) = canvas_obj {
            set_prop_val(vm, obj, "canvas", JsVal::from_obj(c_obj));
        }
        hub.borrow_mut().dom_ctx_objs.insert((sid, canonical), obj);
        JsVal::from_obj(obj)
    }
}

fn make_blob_js(vm: &mut Vm, bytes: Vec<u8>, mime: &str) -> Result<JsVal, VmError> {
    let Some(blob_ctor) = get_prop_val(vm, vm.global, "Blob") else {
        return Ok(crate::helpers::bytes_to_uint8array(vm, bytes));
    };
    let u8_arr = crate::helpers::bytes_to_uint8array(vm, bytes);
    let parts = vm.heap.alloc_array(Some(vm.array_proto), vec![u8_arr]);
    let opts = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, opts, "type", mime);
    vm.construct_value(blob_ctor, &[JsVal::from_obj(parts), JsVal::from_obj(opts)])
}

fn install_offscreen_canvas_and_imagedata(
    vm: &mut Vm,
    offscreen_proto: ObjId,
    hub: &Rc<RefCell<CanvasHostHub>>,
) {
    // ImageData constructor
    let id_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let _ = def_global_host_ctor(
        vm,
        "ImageData",
        id_proto,
        vec![id_proto],
        Rc::new(|vm, _this, args| {
            let first = args.first().copied().unwrap_or(JsVal::from_i32(1));
            if first.as_obj().is_some() {
                let raw = crate::helpers::extract_bytes(vm, first)?;
                let width = vm
                    .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1)))
                    .clamp(1.0, 4096.0) as u32;
                let height = args.get(2).copied().map_or_else(
                    || ((raw.len() / 4) / (width.max(1) as usize)).max(1) as u32,
                    |v| vm.to_number(v).clamp(1.0, 4096.0) as u32,
                );
                let mut padded = raw;
                padded.resize((width as usize) * (height as usize) * 4, 0);
                return Ok(JsVal::from_obj(alloc_image_data(vm, width, height, padded)));
            }
            let width = vm.to_number(first).clamp(1.0, 4096.0) as u32;
            let height = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4096.0) as u32;
            let bytes = vec![0_u8; (width as usize) * (height as usize) * 4];
            Ok(JsVal::from_obj(alloc_image_data(vm, width, height, bytes)))
        }),
    );

    // OffscreenCanvas.prototype methods
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        offscreen_proto,
        "getContext",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::NULL);
            };
            let Some(sid) = get_prop_val(vm, oid, "__velo_canvas_sid").and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::NULL);
            };
            let kind = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            Ok(create_context_for_surface(vm, &h, sid, Some(oid), &kind))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        offscreen_proto,
        "convertToBlob",
        vec![],
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            if let Some(oid) = this.as_obj()
                && let Some(sid) =
                    get_prop_val(vm, oid, "__velo_canvas_sid").and_then(JsVal::as_i32)
                && let Some(png_bytes) =
                    h.borrow().surfaces.get(&sid).map(CanvasSurface::encode_png)
            {
                let blob = make_blob_js(vm, png_bytes, "image/png")?;
                resolve_promise(vm, promise, blob);
            } else {
                resolve_promise(vm, promise, JsVal::NULL);
            }
            Ok(JsVal::from_obj(promise))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        offscreen_proto,
        "transferToImageBitmap",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::NULL);
            };
            let Some(sid) = get_prop_val(vm, oid, "__velo_canvas_sid").and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::NULL);
            };
            let snap = h
                .borrow()
                .surfaces
                .get(&sid)
                .map(|s| (s.width, s.height, s.pixels.clone()));
            let Some((width, height, pixels)) = snap else {
                return Ok(JsVal::NULL);
            };
            let new_sid = {
                let mut st = h.borrow_mut();
                let new_sid = st.create_offscreen_surface(width, height);
                if let Some(s) = st.surfaces.get_mut(&new_sid) {
                    s.pixels = pixels;
                }
                new_sid
            };
            let bmp = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, bmp, "__velo_canvas_sid", JsVal::from_i32(new_sid));
            set_prop_val(vm, bmp, "width", JsVal::from_i32(width as i32));
            set_prop_val(vm, bmp, "height", JsVal::from_i32(height as i32));
            Ok(JsVal::from_obj(bmp))
        }),
    );

    let h = Rc::clone(hub);
    let _ = def_global_host_ctor(
        vm,
        "OffscreenCanvas",
        offscreen_proto,
        vec![offscreen_proto],
        Rc::new(move |vm, _this, args| {
            let width = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(300)))
                .clamp(1.0, 4096.0) as u32;
            let height = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(150)))
                .clamp(1.0, 4096.0) as u32;
            let sid = h.borrow_mut().create_offscreen_surface(width, height);
            let obj = vm.heap.alloc_plain(Some(offscreen_proto));
            set_prop_val(vm, obj, "__velo_canvas_sid", JsVal::from_i32(sid));
            set_prop_val(vm, obj, "width", JsVal::from_i32(width as i32));
            set_prop_val(vm, obj, "height", JsVal::from_i32(height as i32));
            Ok(JsVal::from_obj(obj))
        }),
    );
}

fn install_dom_canvas_hooks(vm: &mut Vm, hub: &Rc<RefCell<CanvasHostHub>>) {
    let h_get = Rc::clone(hub);
    vm.host_dom_get_hooks.push(Rc::new(move |vm, nid, prop| {
        let is_canvas = vm
            .dom
            .as_ref()
            .and_then(|d| d.doc.tag_name(nid))
            .is_some_and(|t| t == "canvas");
        if !is_canvas {
            return None;
        }
        match prop {
            "width" => {
                let sid = h_get.borrow_mut().ensure_dom_canvas(vm, nid);
                let width = h_get.borrow().surfaces.get(&sid).map_or(300, |s| s.width);
                Some(Ok(JsVal::from_i32(width as i32)))
            }
            "height" => {
                let sid = h_get.borrow_mut().ensure_dom_canvas(vm, nid);
                let height = h_get.borrow().surfaces.get(&sid).map_or(150, |s| s.height);
                Some(Ok(JsVal::from_i32(height as i32)))
            }
            "getContext" => {
                let h = Rc::clone(&h_get);
                let f = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "getContext",
                    vec![],
                    Rc::new(move |vm, this, args| {
                        let sid = h.borrow_mut().ensure_dom_canvas(vm, nid);
                        let kind = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
                        Ok(create_context_for_surface(
                            vm,
                            &h,
                            sid,
                            this.as_obj(),
                            &kind,
                        ))
                    }),
                );
                Some(Ok(JsVal::from_obj(f)))
            }
            "toDataURL" => {
                let h = Rc::clone(&h_get);
                let f = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "toDataURL",
                    vec![],
                    Rc::new(move |vm, _this, _args| {
                        let sid = h.borrow_mut().ensure_dom_canvas(vm, nid);
                        let png_bytes = h
                            .borrow()
                            .surfaces
                            .get(&sid)
                            .map(CanvasSurface::encode_png)
                            .unwrap_or_default();
                        let url = format!("data:image/png;base64,{}", B64_STD.encode(&png_bytes));
                        Ok(JsVal::from_str(vm.heap.strings.intern(&url)))
                    }),
                );
                Some(Ok(JsVal::from_obj(f)))
            }
            "toBlob" => {
                let h = Rc::clone(&h_get);
                let f = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "toBlob",
                    vec![],
                    Rc::new(move |vm, _this, args| {
                        let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                        let sid = h.borrow_mut().ensure_dom_canvas(vm, nid);
                        let png_bytes = h
                            .borrow()
                            .surfaces
                            .get(&sid)
                            .map(CanvasSurface::encode_png)
                            .unwrap_or_default();
                        let blob = make_blob_js(vm, png_bytes, "image/png")?;
                        if cb.as_obj().is_some() {
                            vm.event_loop.enqueue_microtask(cb, vec![blob]);
                        }
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                Some(Ok(JsVal::from_obj(f)))
            }
            _ => None,
        }
    }));

    let h_set = Rc::clone(hub);
    vm.host_dom_set_hooks
        .push(Rc::new(move |vm, nid, prop, val| {
            let is_canvas = vm
                .dom
                .as_ref()
                .and_then(|d| d.doc.tag_name(nid))
                .is_some_and(|t| t == "canvas");
            if !is_canvas {
                return None;
            }
            match prop {
                "width" => {
                    let new_w = vm.to_number(val).clamp(1.0, 4096.0) as u32;
                    let sid = h_set.borrow_mut().ensure_dom_canvas(vm, nid);
                    let mut st = h_set.borrow_mut();
                    if let Some(surf) = st.surfaces.get_mut(&sid) {
                        let cur_h = surf.height;
                        surf.resize(new_w, cur_h);
                    }
                    Some(Ok(()))
                }
                "height" => {
                    let new_h = vm.to_number(val).clamp(1.0, 4096.0) as u32;
                    let sid = h_set.borrow_mut().ensure_dom_canvas(vm, nid);
                    let mut st = h_set.borrow_mut();
                    if let Some(surf) = st.surfaces.get_mut(&sid) {
                        let cur_w = surf.width;
                        surf.resize(cur_w, new_h);
                    }
                    Some(Ok(()))
                }
                _ => None,
            }
        }));
}

fn resolve_style_from_map(
    style: &PaintStyle,
    grads: &HashMap<i32, CanvasGradientData>,
    alpha: f64,
    px: f64,
    py: f64,
) -> [u8; 4] {
    let base = match style {
        PaintStyle::Color(rgba) => *rgba,
        PaintStyle::Gradient(gid) => grads.get(gid).map_or(Rgba::BLACK, |g| g.sample(px, py)),
    };
    let eff_a = (f64::from(base.a) * alpha.clamp(0.0, 1.0))
        .clamp(0.0, 255.0)
        .round() as u8;
    [base.r, base.g, base.b, eff_a]
}

fn fill_polygon(
    surf: &mut CanvasSurface,
    poly: &[(f64, f64)],
    style: &PaintStyle,
    grads: &HashMap<i32, CanvasGradientData>,
    alpha: f64,
) {
    if poly.len() < 3 {
        return;
    }
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(_, py) in poly {
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    let y_start = (min_y.floor() as i32).max(0);
    let y_end = (max_y.ceil() as i32).min(surf.height as i32 - 1);
    if y_start > y_end {
        return;
    }
    let mut intersections = Vec::new();
    for py in y_start..=y_end {
        let scan_y = f64::from(py) + 0.5;
        intersections.clear();
        for idx in 0..poly.len() {
            let (x1, y1) = poly[idx];
            let (x2, y2) = poly[(idx + 1) % poly.len()];
            let cond = (y1 <= scan_y && y2 > scan_y) || (y2 <= scan_y && y1 > scan_y);
            if cond {
                let ratio = (scan_y - y1) / (y2 - y1);
                intersections.push(x1 + ratio * (x2 - x1));
            }
        }
        intersections.sort_by(f64::total_cmp);
        for span in intersections.as_chunks::<2>().0 {
            let x_start = (span[0].floor() as i32).max(0);
            let x_end = (span[1].ceil() as i32).min(surf.width as i32);
            for px in x_start..x_end {
                let col = resolve_style_from_map(style, grads, alpha, f64::from(px) + 0.5, scan_y);
                surf.blend_pixel(px, py, col);
            }
        }
    }
}

fn stroke_segment(
    surf: &mut CanvasSurface,
    start: (f64, f64),
    end: (f64, f64),
    line_width: f64,
    style: &PaintStyle,
    grads: &HashMap<i32, CanvasGradientData>,
    alpha: f64,
) {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let radius = ((line_width * 0.5).floor() as i32).max(0);
    for step in 0..=steps {
        let frac = f64::from(step) / f64::from(steps);
        let cx = (start.0 + dx * frac).round() as i32;
        let cy = (start.1 + dy * frac).round() as i32;
        for oy in -radius..=radius {
            for ox in -radius..=radius {
                let px = cx + ox;
                let py = cy + oy;
                let col = resolve_style_from_map(style, grads, alpha, f64::from(px), f64::from(py));
                surf.blend_pixel(px, py, col);
            }
        }
    }
}

/// Compact deterministic glyph stamp for `fillText`/`strokeText` (zero external font tables).
fn draw_bitmap_text(
    surf: &mut CanvasSurface,
    text: &str,
    origin_x: f64,
    baseline_y: f64,
    font_px: f64,
    color: [u8; 4],
) {
    let scale = (font_px / 8.0).round().clamp(1.0, 6.0) as i32;
    let glyph_h = 7 * scale;
    let top_y = baseline_y.round() as i32 - glyph_h;
    let mut cursor_x = origin_x.round() as i32;
    for ch in text.chars() {
        if !ch.is_whitespace() {
            // Deterministic 5x7 box-pattern derived from codepoint bits (reproducible pixel coverage)
            let code = ch as u32;
            for row in 0..7 {
                for col in 0..5 {
                    let bit = ((code.wrapping_mul(31) ^ (row * 7 + col)) & 1) == 0
                        || row == 0
                        || row == 6
                        || col == 0;
                    if bit {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                surf.blend_pixel(
                                    cursor_x + col as i32 * scale + sx,
                                    top_y + row as i32 * scale + sy,
                                    color,
                                );
                            }
                        }
                    }
                }
            }
        }
        cursor_x += 6 * scale;
    }
}
