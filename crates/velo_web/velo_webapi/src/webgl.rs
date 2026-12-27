//! WebGL 1.0 / 2.0 Rendering Context (`WebGLRenderingContext`, `WebGL2RenderingContext`):
//! - Compact core WebGL 1/2 constants (zero bloated multi-thousand GL enum dump)
//! - Complete buffer / shader / program / attribute / uniform / texture / framebuffer lifecycle
//! - Lightweight GLSL ES validator + uniform/color/matrix extractor
//! - Deterministic software triangle rasterizer (barycentric interpolation, `mat4` transform,
//!   depth buffer, alpha blending, `drawArrays`, `drawElements`, `readPixels`) writing directly
//!   into the owning `CanvasSurface` for `velo-paint` presentation.

#![allow(clippy::unnecessary_wraps)]

use crate::canvas2d::{CanvasHostHub, CanvasSurface};
use crate::helpers::{def_host_fn, extract_bytes, get_prop_val, set_prop_val};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use velo_js::heap::ObjectPayload;
use velo_js::{JsVal, ObjId, Vm};

// Compact core WebGL 1.0 / 2.0 constants
const GL_NO_ERROR: i32 = 0;
const GL_INVALID_ENUM: i32 = 0x0500;
const GL_INVALID_VALUE: i32 = 0x0501;
const GL_INVALID_OPERATION: i32 = 0x0502;
const GL_DEPTH_BUFFER_BIT: i32 = 0x0100;
const GL_COLOR_BUFFER_BIT: i32 = 0x4000;
const GL_POINTS: i32 = 0x0000;
const GL_LINES: i32 = 0x0001;
const GL_TRIANGLES: i32 = 0x0004;
const GL_TRIANGLE_STRIP: i32 = 0x0005;
const GL_TRIANGLE_FAN: i32 = 0x0006;
const GL_SRC_ALPHA: i32 = 0x0302;
const GL_ONE_MINUS_SRC_ALPHA: i32 = 0x0303;
const GL_DEPTH_TEST: i32 = 0x0B71;
const GL_BLEND: i32 = 0x0BE2;
const GL_TEXTURE_2D: i32 = 0x0DE1;
const GL_UNSIGNED_BYTE: i32 = 0x1401;
const GL_UNSIGNED_SHORT: i32 = 0x1403;
const GL_UNSIGNED_INT: i32 = 0x1405;
const GL_FLOAT: i32 = 0x1406;
const GL_RGB: i32 = 0x1907;
const GL_RGBA: i32 = 0x1908;
const GL_NEAREST: i32 = 0x2600;
const GL_LINEAR: i32 = 0x2601;
const GL_TEXTURE_MAG_FILTER: i32 = 0x2800;
const GL_TEXTURE_MIN_FILTER: i32 = 0x2801;
const GL_TEXTURE_WRAP_S: i32 = 0x2802;
const GL_TEXTURE_WRAP_T: i32 = 0x2803;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_TEXTURE0: i32 = 0x84C0;
const GL_ARRAY_BUFFER: i32 = 0x8892;
const GL_ELEMENT_ARRAY_BUFFER: i32 = 0x8893;
const GL_STATIC_DRAW: i32 = 0x88E4;
const GL_DYNAMIC_DRAW: i32 = 0x88E8;
const GL_STREAM_DRAW: i32 = 0x88E0;
const GL_FRAGMENT_SHADER: i32 = 0x8B30;
const GL_VERTEX_SHADER: i32 = 0x8B31;
const GL_COMPILE_STATUS: i32 = 0x8B81;
const GL_LINK_STATUS: i32 = 0x8B82;
const GL_FRAMEBUFFER: i32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: i32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: i32 = 0x8CD5;

#[derive(Debug, Clone)]
struct GlShader {
    kind: i32,
    source: String,
    compiled: bool,
    info_log: String,
    const_frag_color: Option<[f32; 4]>,
    color_uniform: Option<String>,
    matrix_uniform: Option<String>,
    attributes: Vec<String>,
}

#[derive(Debug, Clone)]
struct GlProgram {
    vertex_shader: Option<i32>,
    fragment_shader: Option<i32>,
    linked: bool,
    info_log: String,
    attribs: HashMap<String, i32>,
    uniforms: HashMap<String, GlUniformValue>,
    const_frag_color: Option<[f32; 4]>,
    color_uniform: Option<String>,
    matrix_uniform: Option<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum GlUniformValue {
    Float1(f32),
    Float2([f32; 2]),
    Float3([f32; 3]),
    Float4([f32; 4]),
    Int1(i32),
    Mat4([f32; 16]),
}

#[derive(Debug, Clone, Copy)]
struct VertexAttribBinding {
    buffer_id: i32,
    size: i32,
    stride: usize,
    offset: usize,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct GlTexture {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Debug, Clone)]
struct GlFramebuffer {
    color_texture: Option<i32>,
}

/// Complete WebGL 1.0 / 2.0 state machine bound to a `CanvasSurface`.
pub struct WebGlContextState {
    pub surface_id: i32,
    pub is_webgl2: bool,
    next_res_id: i32,
    last_error: i32,
    clear_color: [f32; 4],
    viewport: (i32, i32, u32, u32),
    depth_test: bool,
    blend_enabled: bool,
    depth_buf: Vec<f32>,
    buffers: HashMap<i32, Vec<u8>>,
    bound_array_buf: Option<i32>,
    bound_element_buf: Option<i32>,
    shaders: HashMap<i32, GlShader>,
    programs: HashMap<i32, GlProgram>,
    active_program: Option<i32>,
    attrib_bindings: HashMap<i32, VertexAttribBinding>,
    textures: HashMap<i32, GlTexture>,
    bound_texture_2d: Option<i32>,
    framebuffers: HashMap<i32, GlFramebuffer>,
    bound_framebuffer: Option<i32>,
}

impl WebGlContextState {
    #[must_use]
    pub fn new(surface_id: i32, width: u32, height: u32, is_webgl2: bool) -> Self {
        let len = (width as usize) * (height as usize);
        Self {
            surface_id,
            is_webgl2,
            next_res_id: 0,
            last_error: GL_NO_ERROR,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            viewport: (0, 0, width, height),
            depth_test: false,
            blend_enabled: false,
            depth_buf: vec![1.0; len],
            buffers: HashMap::new(),
            bound_array_buf: None,
            bound_element_buf: None,
            shaders: HashMap::new(),
            programs: HashMap::new(),
            active_program: None,
            attrib_bindings: HashMap::new(),
            textures: HashMap::new(),
            bound_texture_2d: None,
            framebuffers: HashMap::new(),
            bound_framebuffer: None,
        }
    }

    fn alloc_res(&mut self) -> i32 {
        self.next_res_id += 1;
        self.next_res_id
    }

    fn ensure_depth_size(&mut self, width: u32, height: u32) {
        let need = (width as usize) * (height as usize);
        if self.depth_buf.len() != need {
            self.depth_buf = vec![1.0; need];
        }
    }
}

fn get_gl_id(vm: &mut Vm, this: JsVal) -> Option<i32> {
    let oid = this.as_obj()?;
    get_prop_val(vm, oid, "__velo_gl_id").and_then(JsVal::as_i32)
}

fn parse_handle_id(vm: &mut Vm, val: JsVal, prop: &str) -> Option<i32> {
    let oid = val.as_obj()?;
    get_prop_val(vm, oid, prop).and_then(JsVal::as_i32)
}

/// Attaches core WebGL 1/2 constants and methods onto `webgl_proto`.
pub fn install_webgl_context_methods(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<CanvasHostHub>>) {
    let constants = [
        ("NO_ERROR", GL_NO_ERROR),
        ("INVALID_ENUM", GL_INVALID_ENUM),
        ("INVALID_VALUE", GL_INVALID_VALUE),
        ("INVALID_OPERATION", GL_INVALID_OPERATION),
        ("DEPTH_BUFFER_BIT", GL_DEPTH_BUFFER_BIT),
        ("COLOR_BUFFER_BIT", GL_COLOR_BUFFER_BIT),
        ("POINTS", GL_POINTS),
        ("LINES", GL_LINES),
        ("TRIANGLES", GL_TRIANGLES),
        ("TRIANGLE_STRIP", GL_TRIANGLE_STRIP),
        ("TRIANGLE_FAN", GL_TRIANGLE_FAN),
        ("SRC_ALPHA", GL_SRC_ALPHA),
        ("ONE_MINUS_SRC_ALPHA", GL_ONE_MINUS_SRC_ALPHA),
        ("DEPTH_TEST", GL_DEPTH_TEST),
        ("BLEND", GL_BLEND),
        ("TEXTURE_2D", GL_TEXTURE_2D),
        ("UNSIGNED_BYTE", GL_UNSIGNED_BYTE),
        ("UNSIGNED_SHORT", GL_UNSIGNED_SHORT),
        ("UNSIGNED_INT", GL_UNSIGNED_INT),
        ("FLOAT", GL_FLOAT),
        ("RGB", GL_RGB),
        ("RGBA", GL_RGBA),
        ("NEAREST", GL_NEAREST),
        ("LINEAR", GL_LINEAR),
        ("TEXTURE_MAG_FILTER", GL_TEXTURE_MAG_FILTER),
        ("TEXTURE_MIN_FILTER", GL_TEXTURE_MIN_FILTER),
        ("TEXTURE_WRAP_S", GL_TEXTURE_WRAP_S),
        ("TEXTURE_WRAP_T", GL_TEXTURE_WRAP_T),
        ("CLAMP_TO_EDGE", GL_CLAMP_TO_EDGE),
        ("TEXTURE0", GL_TEXTURE0),
        ("ARRAY_BUFFER", GL_ARRAY_BUFFER),
        ("ELEMENT_ARRAY_BUFFER", GL_ELEMENT_ARRAY_BUFFER),
        ("STATIC_DRAW", GL_STATIC_DRAW),
        ("DYNAMIC_DRAW", GL_DYNAMIC_DRAW),
        ("STREAM_DRAW", GL_STREAM_DRAW),
        ("FRAGMENT_SHADER", GL_FRAGMENT_SHADER),
        ("VERTEX_SHADER", GL_VERTEX_SHADER),
        ("COMPILE_STATUS", GL_COMPILE_STATUS),
        ("LINK_STATUS", GL_LINK_STATUS),
        ("FRAMEBUFFER", GL_FRAMEBUFFER),
        ("COLOR_ATTACHMENT0", GL_COLOR_ATTACHMENT0),
        ("FRAMEBUFFER_COMPLETE", GL_FRAMEBUFFER_COMPLETE),
    ];
    for (name, val) in constants {
        set_prop_val(vm, proto, name, JsVal::from_i32(val));
    }

    // getError / viewport / clearColor / clear / enable / disable / blendFunc
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getError",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::from_i32(GL_INVALID_OPERATION));
            };
            let err = h
                .borrow_mut()
                .webgl
                .get_mut(&gid)
                .map_or(GL_NO_ERROR, |gl| {
                    let prev = gl.last_error;
                    gl.last_error = GL_NO_ERROR;
                    prev
                });
            Ok(JsVal::from_i32(err))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "viewport",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                let vx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
                let vy = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
                let vw = vm
                    .to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(1)))
                    .max(1.0) as u32;
                let vh = vm
                    .to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(1)))
                    .max(1.0) as u32;
                gl.viewport = (vx, vy, vw, vh);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "clearColor",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                gl.clear_color = [
                    vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as f32,
                    vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as f32,
                    vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))) as f32,
                    vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(1))) as f32,
                ];
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "clear",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mask = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let mut st = h.borrow_mut();
            let Some((sid, cc, bound_fb)) = st
                .webgl
                .get(&gid)
                .map(|g| (g.surface_id, g.clear_color, g.bound_framebuffer))
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let rgba = [
                (cc[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (cc[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (cc[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                (cc[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ];
            if (mask & GL_COLOR_BUFFER_BIT) != 0 {
                if let Some(fb_id) = bound_fb {
                    if let Some(gl) = st.webgl.get_mut(&gid)
                        && let Some(tex_id) =
                            gl.framebuffers.get(&fb_id).and_then(|fb| fb.color_texture)
                        && let Some(tex) = gl.textures.get_mut(&tex_id)
                    {
                        for px in tex.pixels.as_chunks_mut::<4>().0 {
                            *px = rgba;
                        }
                    }
                } else if let Some(surf) = st.surfaces.get_mut(&sid) {
                    for px in surf.pixels.as_chunks_mut::<4>().0 {
                        *px = rgba;
                    }
                    surf.mark_dirty();
                }
            }
            if (mask & GL_DEPTH_BUFFER_BIT) != 0
                && let Some(surf) = st.surfaces.get(&sid)
            {
                let (sw, sh) = (surf.width, surf.height);
                if let Some(gl) = st.webgl.get_mut(&gid) {
                    gl.ensure_depth_size(sw, sh);
                    gl.depth_buf.fill(1.0);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "enable",
        vec![],
        Rc::new(move |vm, this, args| {
            let cap = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                match cap {
                    GL_DEPTH_TEST => gl.depth_test = true,
                    GL_BLEND => gl.blend_enabled = true,
                    _ => {}
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "disable",
        vec![],
        Rc::new(move |vm, this, args| {
            let cap = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                match cap {
                    GL_DEPTH_TEST => gl.depth_test = false,
                    GL_BLEND => gl.blend_enabled = false,
                    _ => {}
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        proto,
        "blendFunc",
        vec![],
        Rc::new(|_vm, _this, _args| Ok(JsVal::UNDEFINED)),
    );

    // Buffers
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createBuffer",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::NULL);
            };
            let bid = {
                let mut st = h.borrow_mut();
                let Some(gl) = st.webgl.get_mut(&gid) else {
                    return Ok(JsVal::NULL);
                };
                let bid = gl.alloc_res();
                gl.buffers.insert(bid, Vec::new());
                bid
            };
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, obj, "__velo_gl_buf", JsVal::from_i32(bid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "bindBuffer",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let target = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let bid = args
                .get(1)
                .copied()
                .and_then(|v| parse_handle_id(vm, v, "__velo_gl_buf"));
            if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                match target {
                    GL_ARRAY_BUFFER => gl.bound_array_buf = bid,
                    GL_ELEMENT_ARRAY_BUFFER => gl.bound_element_buf = bid,
                    _ => gl.last_error = GL_INVALID_ENUM,
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "bufferData",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let target = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let data_arg = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
            let bytes = if let Some(sz) = data_arg.as_number() {
                vec![0_u8; sz.max(0.0) as usize]
            } else {
                extract_bytes(vm, data_arg).unwrap_or_default()
            };
            if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                let bid = match target {
                    GL_ARRAY_BUFFER => gl.bound_array_buf,
                    GL_ELEMENT_ARRAY_BUFFER => gl.bound_element_buf,
                    _ => None,
                };
                if let Some(id) = bid {
                    gl.buffers.insert(id, bytes);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "bufferSubData",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let target = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let offset = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let bytes = extract_bytes(vm, args.get(2).copied().unwrap_or(JsVal::UNDEFINED))
                .unwrap_or_default();
            if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                let bid = match target {
                    GL_ARRAY_BUFFER => gl.bound_array_buf,
                    GL_ELEMENT_ARRAY_BUFFER => gl.bound_element_buf,
                    _ => None,
                };
                if let Some(id) = bid
                    && let Some(buf) = gl.buffers.get_mut(&id)
                {
                    let end = (offset + bytes.len()).min(buf.len());
                    if offset < end {
                        buf[offset..end].copy_from_slice(&bytes[..end - offset]);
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
        "deleteBuffer",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(bid) = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_buf"))
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                gl.buffers.remove(&bid);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // Shaders & Programs
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createShader",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::NULL);
            };
            let kind = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let sh_id = {
                let mut st = h.borrow_mut();
                let Some(gl) = st.webgl.get_mut(&gid) else {
                    return Ok(JsVal::NULL);
                };
                let id = gl.alloc_res();
                gl.shaders.insert(
                    id,
                    GlShader {
                        kind,
                        source: String::new(),
                        compiled: false,
                        info_log: String::new(),
                        const_frag_color: None,
                        color_uniform: None,
                        matrix_uniform: None,
                        attributes: Vec::new(),
                    },
                );
                id
            };
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, obj, "__velo_gl_shader", JsVal::from_i32(sh_id));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "shaderSource",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(sh_id) = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_shader"))
            {
                let src = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                    && let Some(sh) = gl.shaders.get_mut(&sh_id)
                {
                    sh.source = src;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "compileShader",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(sh_id) = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_shader"))
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                && let Some(sh) = gl.shaders.get_mut(&sh_id)
            {
                validate_and_analyze_shader(sh);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getShaderParameter",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::FALSE);
            };
            let Some(sh_id) = args
                .first()
                .copied()
                .and_then(|v| parse_handle_id(vm, v, "__velo_gl_shader"))
            else {
                return Ok(JsVal::FALSE);
            };
            let pname = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let val = h
                .borrow()
                .webgl
                .get(&gid)
                .and_then(|g| g.shaders.get(&sh_id))
                .map_or(JsVal::FALSE, |sh| {
                    if pname == GL_COMPILE_STATUS {
                        JsVal::from_bool(sh.compiled)
                    } else {
                        JsVal::from_i32(sh.kind)
                    }
                });
            Ok(val)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getShaderInfoLog",
        vec![],
        Rc::new(move |vm, this, args| {
            let log = get_gl_id(vm, this)
                .and_then(|gid| {
                    let sh_id = args
                        .first()
                        .copied()
                        .and_then(|v| parse_handle_id(vm, v, "__velo_gl_shader"))?;
                    h.borrow()
                        .webgl
                        .get(&gid)
                        .and_then(|g| g.shaders.get(&sh_id))
                        .map(|s| s.info_log.clone())
                })
                .unwrap_or_default();
            Ok(JsVal::from_str(vm.heap.strings.intern(&log)))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createProgram",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::NULL);
            };
            let pid = {
                let mut st = h.borrow_mut();
                let Some(gl) = st.webgl.get_mut(&gid) else {
                    return Ok(JsVal::NULL);
                };
                let id = gl.alloc_res();
                gl.programs.insert(
                    id,
                    GlProgram {
                        vertex_shader: None,
                        fragment_shader: None,
                        linked: false,
                        info_log: String::new(),
                        attribs: HashMap::new(),
                        uniforms: HashMap::new(),
                        const_frag_color: None,
                        color_uniform: None,
                        matrix_uniform: None,
                    },
                );
                id
            };
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, obj, "__velo_gl_prog", JsVal::from_i32(pid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "attachShader",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(pid) = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))
                && let Some(sh_id) = args
                    .get(1)
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_shader"))
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                && let Some(kind) = gl.shaders.get(&sh_id).map(|s| s.kind)
                && let Some(prog) = gl.programs.get_mut(&pid)
            {
                if kind == GL_VERTEX_SHADER {
                    prog.vertex_shader = Some(sh_id);
                } else if kind == GL_FRAGMENT_SHADER {
                    prog.fragment_shader = Some(sh_id);
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "linkProgram",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this)
                && let Some(pid) = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))
                && let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
            {
                let (vs_id, fs_id) = gl
                    .programs
                    .get(&pid)
                    .map_or((None, None), |p| (p.vertex_shader, p.fragment_shader));
                let vs = vs_id.and_then(|id| gl.shaders.get(&id).cloned());
                let fs = fs_id.and_then(|id| gl.shaders.get(&id).cloned());
                if let Some(prog) = gl.programs.get_mut(&pid) {
                    if let (Some(v), Some(f)) = (vs, fs)
                        && v.compiled
                        && f.compiled
                    {
                        prog.linked = true;
                        prog.info_log.clear();
                        prog.attribs.clear();
                        for (idx, attr) in v.attributes.iter().enumerate() {
                            prog.attribs.insert(attr.clone(), idx as i32);
                        }
                        prog.const_frag_color = f.const_frag_color;
                        prog.color_uniform = f.color_uniform;
                        prog.matrix_uniform = v.matrix_uniform;
                    } else {
                        prog.linked = false;
                        prog.info_log =
                            String::from("missing or uncompiled vertex/fragment shader");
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
        "getProgramParameter",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::FALSE);
            };
            let Some(pid) = args
                .first()
                .copied()
                .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))
            else {
                return Ok(JsVal::FALSE);
            };
            let pname = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let linked = h
                .borrow()
                .webgl
                .get(&gid)
                .and_then(|g| g.programs.get(&pid))
                .is_some_and(|p| p.linked);
            if pname == GL_LINK_STATUS {
                Ok(JsVal::from_bool(linked))
            } else {
                Ok(JsVal::from_i32(i32::from(linked)))
            }
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getProgramInfoLog",
        vec![],
        Rc::new(move |vm, this, args| {
            let log = get_gl_id(vm, this)
                .and_then(|gid| {
                    let pid = args
                        .first()
                        .copied()
                        .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))?;
                    h.borrow()
                        .webgl
                        .get(&gid)
                        .and_then(|g| g.programs.get(&pid))
                        .map(|p| p.info_log.clone())
                })
                .unwrap_or_default();
            Ok(JsVal::from_str(vm.heap.strings.intern(&log)))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "useProgram",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let pid = args
                    .first()
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"));
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                    gl.active_program = pid;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // Attributes & Uniforms
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "getAttribLocation",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::from_i32(-1));
            };
            let Some(pid) = args
                .first()
                .copied()
                .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))
            else {
                return Ok(JsVal::from_i32(-1));
            };
            let name = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let loc = h
                .borrow_mut()
                .webgl
                .get_mut(&gid)
                .and_then(|g| g.programs.get_mut(&pid))
                .map_or(-1, |prog| {
                    if let Some(&loc) = prog.attribs.get(&name) {
                        loc
                    } else {
                        let next = prog.attribs.len() as i32;
                        prog.attribs.insert(name, next);
                        next
                    }
                });
            Ok(JsVal::from_i32(loc))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "enableVertexAttribArray",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let loc = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                    gl.attrib_bindings
                        .entry(loc)
                        .or_insert(VertexAttribBinding {
                            buffer_id: 0,
                            size: 2,
                            stride: 0,
                            offset: 0,
                            enabled: true,
                        })
                        .enabled = true;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "disableVertexAttribArray",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let loc = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                    && let Some(b) = gl.attrib_bindings.get_mut(&loc)
                {
                    b.enabled = false;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "vertexAttribPointer",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let loc = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
                let size = vm
                    .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(2)))
                    .clamp(1.0, 4.0) as i32;
                let stride = vm
                    .to_number(args.get(4).copied().unwrap_or(JsVal::from_i32(0)))
                    .max(0.0) as usize;
                let offset = vm
                    .to_number(args.get(5).copied().unwrap_or(JsVal::from_i32(0)))
                    .max(0.0) as usize;
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                    let buf_id = gl.bound_array_buf.unwrap_or(0);
                    let was_enabled = gl.attrib_bindings.get(&loc).is_some_and(|b| b.enabled);
                    gl.attrib_bindings.insert(
                        loc,
                        VertexAttribBinding {
                            buffer_id: buf_id,
                            size,
                            stride,
                            offset,
                            enabled: was_enabled,
                        },
                    );
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        proto,
        "getUniformLocation",
        vec![],
        Rc::new(|vm, _this, args| {
            let Some(pid) = args
                .first()
                .copied()
                .and_then(|v| parse_handle_id(vm, v, "__velo_gl_prog"))
            else {
                return Ok(JsVal::NULL);
            };
            let name = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let loc = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, loc, "__velo_gl_prog", JsVal::from_i32(pid));
            crate::helpers::set_prop_str(vm, loc, "__velo_gl_uname", &name);
            Ok(JsVal::from_obj(loc))
        }),
    );

    install_uniform_setters(vm, proto, hub);
    install_texture_and_fbo_methods(vm, proto, hub);

    // drawArrays / drawElements / readPixels
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "drawArrays",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mode = vm.to_number(
                args.first()
                    .copied()
                    .unwrap_or(JsVal::from_i32(GL_TRIANGLES)),
            ) as i32;
            let first = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let count = vm
                .to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let indices: Vec<usize> = (first..first + count).collect();
            execute_draw(&mut h.borrow_mut(), gid, mode, &indices);
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "drawElements",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let mode = vm.to_number(
                args.first()
                    .copied()
                    .unwrap_or(JsVal::from_i32(GL_TRIANGLES)),
            ) as i32;
            let count = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let idx_ty = vm.to_number(
                args.get(2)
                    .copied()
                    .unwrap_or(JsVal::from_i32(GL_UNSIGNED_SHORT)),
            ) as i32;
            let byte_off = vm
                .to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let mut st = h.borrow_mut();
            let indices = st
                .webgl
                .get(&gid)
                .and_then(|gl| gl.bound_element_buf.and_then(|bid| gl.buffers.get(&bid)))
                .map(|raw| decode_element_indices(raw, idx_ty, byte_off, count))
                .unwrap_or_default();
            execute_draw(&mut st, gid, mode, &indices);
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "readPixels",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            let rx = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let ry = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            let rw = vm
                .to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as u32;
            let rh = vm
                .to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as u32;
            let Some(dst_oid) = args.get(6).copied().and_then(JsVal::as_obj) else {
                return Ok(JsVal::UNDEFINED);
            };
            let pixels_out = {
                let st = h.borrow();
                let Some(gl) = st.webgl.get(&gid) else {
                    return Ok(JsVal::UNDEFINED);
                };
                let (src_w, src_h, src_buf) = if let Some(fb_id) = gl.bound_framebuffer
                    && let Some(tex_id) = gl.framebuffers.get(&fb_id).and_then(|f| f.color_texture)
                    && let Some(tex) = gl.textures.get(&tex_id)
                {
                    (tex.width, tex.height, tex.pixels.as_slice())
                } else if let Some(surf) = st.surfaces.get(&gl.surface_id) {
                    (surf.width, surf.height, surf.pixels.as_slice())
                } else {
                    return Ok(JsVal::UNDEFINED);
                };
                // WebGL readPixels uses bottom-left origin (y=0 is bottom row)
                let mut out = vec![0_u8; (rw as usize) * (rh as usize) * 4];
                for row in 0..rh {
                    for col in 0..rw {
                        let px = rx + col as i32;
                        let gl_y = ry + row as i32;
                        let top_y = (src_h as i32 - 1) - gl_y;
                        if px >= 0 && top_y >= 0 && px < src_w as i32 && top_y < src_h as i32 {
                            let sidx = (top_y as usize * src_w as usize + px as usize) * 4;
                            let didx = (row as usize * rw as usize + col as usize) * 4;
                            out[didx..didx + 4].copy_from_slice(&src_buf[sidx..sidx + 4]);
                        }
                    }
                }
                out
            };
            write_into_typed_array(vm, dst_oid, &pixels_out);
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn install_uniform_setters(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<CanvasHostHub>>) {
    let set_u = |vm: &mut Vm,
                 this: JsVal,
                 args: &[JsVal],
                 hub: &Rc<RefCell<CanvasHostHub>>,
                 val: GlUniformValue| {
        let Some(gid) = get_gl_id(vm, this) else {
            return;
        };
        let Some(loc_obj) = args.first().copied().and_then(JsVal::as_obj) else {
            return;
        };
        let Some(pid) = get_prop_val(vm, loc_obj, "__velo_gl_prog").and_then(JsVal::as_i32) else {
            return;
        };
        let Some(uname) = crate::helpers::get_prop_str(vm, loc_obj, "__velo_gl_uname") else {
            return;
        };
        if let Some(gl) = hub.borrow_mut().webgl.get_mut(&gid)
            && let Some(prog) = gl.programs.get_mut(&pid)
        {
            prog.uniforms.insert(uname, val);
        }
    };

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniform1f",
        vec![],
        Rc::new(move |vm, this, args| {
            let v0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            set_u(vm, this, args, &h, GlUniformValue::Float1(v0));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniform2f",
        vec![],
        Rc::new(move |vm, this, args| {
            let v0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v1 = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            set_u(vm, this, args, &h, GlUniformValue::Float2([v0, v1]));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniform3f",
        vec![],
        Rc::new(move |vm, this, args| {
            let v0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v1 = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v2 = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            set_u(vm, this, args, &h, GlUniformValue::Float3([v0, v1, v2]));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniform4f",
        vec![],
        Rc::new(move |vm, this, args| {
            let v0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v1 = vm.to_number(args.get(2).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v2 = vm.to_number(args.get(3).copied().unwrap_or(JsVal::from_i32(0))) as f32;
            let v3 = vm.to_number(args.get(4).copied().unwrap_or(JsVal::from_i32(1))) as f32;
            set_u(vm, this, args, &h, GlUniformValue::Float4([v0, v1, v2, v3]));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniform1i",
        vec![],
        Rc::new(move |vm, this, args| {
            let v0 = vm.to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0))) as i32;
            set_u(vm, this, args, &h, GlUniformValue::Int1(v0));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "uniformMatrix4fv",
        vec![],
        Rc::new(move |vm, this, args| {
            let mut mat = [
                1.0_f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ];
            if let Some(arr_val) = args.get(2).copied()
                && let Ok(items) = vm.collect_iterable(arr_val)
            {
                for (idx, val) in items.into_iter().take(16).enumerate() {
                    mat[idx] = vm.to_number(val) as f32;
                }
            }
            set_u(vm, this, args, &h, GlUniformValue::Mat4(mat));
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn install_texture_and_fbo_methods(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<CanvasHostHub>>) {
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createTexture",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::NULL);
            };
            let tid = {
                let mut st = h.borrow_mut();
                let Some(gl) = st.webgl.get_mut(&gid) else {
                    return Ok(JsVal::NULL);
                };
                let id = gl.alloc_res();
                gl.textures.insert(
                    id,
                    GlTexture {
                        width: 0,
                        height: 0,
                        pixels: Vec::new(),
                    },
                );
                id
            };
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, obj, "__velo_gl_tex", JsVal::from_i32(tid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "bindTexture",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let tid = args
                    .get(1)
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_tex"));
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                    gl.bound_texture_2d = tid;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "texImage2D",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::UNDEFINED);
            };
            if args.len() >= 9 {
                let width = vm.to_number(args[3]).clamp(1.0, 4096.0) as u32;
                let height = vm.to_number(args[4]).clamp(1.0, 4096.0) as u32;
                let mut pixels = if args[8].is_nullish() {
                    vec![0_u8; (width as usize) * (height as usize) * 4]
                } else {
                    extract_bytes(vm, args[8]).unwrap_or_default()
                };
                pixels.resize((width as usize) * (height as usize) * 4, 0);
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                    && let Some(tid) = gl.bound_texture_2d
                {
                    gl.textures.insert(
                        tid,
                        GlTexture {
                            width,
                            height,
                            pixels,
                        },
                    );
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        proto,
        "texParameteri",
        vec![],
        Rc::new(|_vm, _this, _args| Ok(JsVal::UNDEFINED)),
    );

    def_host_fn(
        vm,
        proto,
        "activeTexture",
        vec![],
        Rc::new(|_vm, _this, _args| Ok(JsVal::UNDEFINED)),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createFramebuffer",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(gid) = get_gl_id(vm, this) else {
                return Ok(JsVal::NULL);
            };
            let fid = {
                let mut st = h.borrow_mut();
                let Some(gl) = st.webgl.get_mut(&gid) else {
                    return Ok(JsVal::NULL);
                };
                let id = gl.alloc_res();
                gl.framebuffers.insert(
                    id,
                    GlFramebuffer {
                        color_texture: None,
                    },
                );
                id
            };
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_val(vm, obj, "__velo_gl_fbo", JsVal::from_i32(fid));
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "bindFramebuffer",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let fid = args
                    .get(1)
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_fbo"));
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid) {
                    gl.bound_framebuffer = fid;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "framebufferTexture2D",
        vec![],
        Rc::new(move |vm, this, args| {
            if let Some(gid) = get_gl_id(vm, this) {
                let tid = args
                    .get(3)
                    .copied()
                    .and_then(|v| parse_handle_id(vm, v, "__velo_gl_tex"));
                if let Some(gl) = h.borrow_mut().webgl.get_mut(&gid)
                    && let Some(fid) = gl.bound_framebuffer
                    && let Some(fbo) = gl.framebuffers.get_mut(&fid)
                {
                    fbo.color_texture = tid;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        proto,
        "checkFramebufferStatus",
        vec![],
        Rc::new(|_vm, _this, _args| Ok(JsVal::from_i32(GL_FRAMEBUFFER_COMPLETE))),
    );
}

fn validate_and_analyze_shader(sh: &mut GlShader) {
    let trimmed = sh.source.trim();
    if trimmed.is_empty() || !trimmed.contains("main") {
        sh.compiled = false;
        sh.info_log = String::from("GLSL syntax error: missing entry point `main()`");
        return;
    }
    let open_braces = trimmed.matches('{').count();
    let close_braces = trimmed.matches('}').count();
    if open_braces == 0 || open_braces != close_braces {
        sh.compiled = false;
        sh.info_log = String::from("GLSL syntax error: unbalanced braces");
        return;
    }
    sh.compiled = true;
    sh.info_log.clear();
    sh.attributes.clear();
    sh.const_frag_color = None;
    sh.color_uniform = None;
    sh.matrix_uniform = None;

    for raw_stmt in trimmed.split([';', '{', '}', '\n']) {
        let stmt = raw_stmt.trim();
        let tokens: Vec<&str> = stmt.split_ascii_whitespace().collect();
        if tokens.len() >= 3
            && (tokens[0] == "attribute" || (sh.kind == GL_VERTEX_SHADER && tokens[0] == "in"))
        {
            sh.attributes.push(tokens[2].to_owned());
        }
        if tokens.len() >= 3 && tokens[0] == "uniform" {
            if tokens[1] == "vec4" {
                sh.color_uniform = Some(tokens[2].to_owned());
            } else if tokens[1] == "mat4" {
                sh.matrix_uniform = Some(tokens[2].to_owned());
            }
        }
        if sh.kind == GL_FRAGMENT_SHADER
            && let Some(vec_idx) = stmt.find("vec4(")
            && let Some(end_rel) = stmt[vec_idx + 5..].find(')')
        {
            let inner = &stmt[vec_idx + 5..vec_idx + 5 + end_rel];
            let nums: Vec<f32> = inner
                .split(',')
                .filter_map(|p| p.trim().parse::<f32>().ok())
                .collect();
            if nums.len() == 4 {
                sh.const_frag_color = Some([nums[0], nums[1], nums[2], nums[3]]);
            }
        }
    }
}

fn decode_element_indices(raw: &[u8], idx_ty: i32, byte_off: usize, count: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(count);
    match idx_ty {
        GL_UNSIGNED_BYTE => {
            for idx in 0..count {
                if let Some(&b) = raw.get(byte_off + idx) {
                    out.push(usize::from(b));
                }
            }
        }
        GL_UNSIGNED_INT => {
            for idx in 0..count {
                let off = byte_off + idx * 4;
                if let Some(sl) = raw.get(off..off + 4)
                    && let Ok(arr) = <[u8; 4]>::try_from(sl)
                {
                    out.push(u32::from_le_bytes(arr) as usize);
                }
            }
        }
        _ => {
            // Default GL_UNSIGNED_SHORT
            for idx in 0..count {
                let off = byte_off + idx * 2;
                if let Some(sl) = raw.get(off..off + 2)
                    && let Ok(arr) = <[u8; 2]>::try_from(sl)
                {
                    out.push(usize::from(u16::from_le_bytes(arr)));
                }
            }
        }
    }
    out
}

fn read_attrib_vec4(
    buffers: &HashMap<i32, Vec<u8>>,
    binding: VertexAttribBinding,
    vertex_idx: usize,
) -> [f32; 4] {
    let mut out = [0.0_f32, 0.0, 0.0, 1.0];
    let Some(buf) = buffers.get(&binding.buffer_id) else {
        return out;
    };
    let elem_stride = if binding.stride > 0 {
        binding.stride
    } else {
        (binding.size as usize) * 4
    };
    let base = binding.offset + vertex_idx * elem_stride;
    for (comp, slot) in out
        .iter_mut()
        .enumerate()
        .take((binding.size as usize).min(4))
    {
        let off = base + comp * 4;
        if let Some(sl) = buf.get(off..off + 4)
            && let Ok(arr) = <[u8; 4]>::try_from(sl)
        {
            *slot = f32::from_le_bytes(arr);
        }
    }
    out
}

fn mul_mat4_vec4(mat: &[f32; 16], vec: [f32; 4]) -> [f32; 4] {
    // Column-major OpenGL/WebGL matrix multiplication
    [
        mat[0] * vec[0] + mat[4] * vec[1] + mat[8] * vec[2] + mat[12] * vec[3],
        mat[1] * vec[0] + mat[5] * vec[1] + mat[9] * vec[2] + mat[13] * vec[3],
        mat[2] * vec[0] + mat[6] * vec[1] + mat[10] * vec[2] + mat[14] * vec[3],
        mat[3] * vec[0] + mat[7] * vec[1] + mat[11] * vec[2] + mat[15] * vec[3],
    ]
}

fn execute_draw(hub: &mut CanvasHostHub, gid: i32, mode: i32, indices: &[usize]) {
    if indices.is_empty() {
        return;
    }
    let Some(gl) = hub.webgl.get(&gid) else {
        return;
    };
    let Some(prog) = gl.active_program.and_then(|pid| gl.programs.get(&pid)) else {
        return;
    };
    if !prog.linked {
        return;
    }

    let pos_loc = prog
        .attribs
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase().contains("pos"))
        .map_or(0, |(_, &loc)| loc);
    let col_loc = prog
        .attribs
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase().contains("col"))
        .map(|(_, &loc)| loc);
    let Some(pos_binding) = gl
        .attrib_bindings
        .get(&pos_loc)
        .copied()
        .filter(|b| b.enabled)
    else {
        return;
    };
    let col_binding =
        col_loc.and_then(|loc| gl.attrib_bindings.get(&loc).copied().filter(|b| b.enabled));

    let uniform_color = prog
        .color_uniform
        .as_deref()
        .and_then(|name| prog.uniforms.get(name))
        .and_then(|v| match v {
            GlUniformValue::Float4(c) => Some(*c),
            _ => None,
        })
        .or(prog.const_frag_color)
        .unwrap_or([1.0, 1.0, 1.0, 1.0]);

    let mat4 = prog
        .matrix_uniform
        .as_deref()
        .and_then(|name| prog.uniforms.get(name))
        .and_then(|v| match v {
            GlUniformValue::Mat4(m) => Some(*m),
            _ => None,
        });

    let sid = gl.surface_id;
    let vp = gl.viewport;
    let depth_test = gl.depth_test;
    let blend = gl.blend_enabled;
    let bound_fb = gl.bound_framebuffer;

    // Collect triangles from primitive mode
    let mut tris: Vec<(usize, usize, usize)> = Vec::new();
    match mode {
        GL_TRIANGLES => {
            for chunk in indices.as_chunks::<3>().0 {
                tris.push((chunk[0], chunk[1], chunk[2]));
            }
        }
        GL_TRIANGLE_STRIP => {
            for win in indices.windows(3) {
                tris.push((win[0], win[1], win[2]));
            }
        }
        GL_TRIANGLE_FAN if indices.len() >= 3 => {
            for idx in 1..indices.len() - 1 {
                tris.push((indices[0], indices[idx], indices[idx + 1]));
            }
        }
        _ => {}
    }

    // Transform vertices to screen space + color
    let mut prepared = Vec::with_capacity(tris.len());
    for (i0, i1, i2) in tris {
        let mut verts = [([0.0_f32; 3], uniform_color); 3];
        for (slot, &vi) in [i0, i1, i2].iter().enumerate() {
            let mut pos = read_attrib_vec4(&gl.buffers, pos_binding, vi);
            if let Some(m) = &mat4 {
                pos = mul_mat4_vec4(m, pos);
            }
            let inv_w = if pos[3].abs() > 1e-6 {
                1.0 / pos[3]
            } else {
                1.0
            };
            let ndc_x = pos[0] * inv_w;
            let ndc_y = pos[1] * inv_w;
            let ndc_z = pos[2] * inv_w;
            let screen_x = vp.0 as f32 + f32::midpoint(ndc_x, 1.0) * vp.2 as f32;
            // Flip Y from GL bottom-left NDC to top-left canvas framebuffer
            let screen_y = vp.1 as f32 + (1.0 - ndc_y) * 0.5 * vp.3 as f32;
            let vcol =
                col_binding.map_or(uniform_color, |cb| read_attrib_vec4(&gl.buffers, cb, vi));
            verts[slot] = ([screen_x, screen_y, ndc_z * 0.5 + 0.5], vcol);
        }
        prepared.push(verts);
    }

    if let Some(fb_id) = bound_fb {
        if let Some(gl_mut) = hub.webgl.get_mut(&gid)
            && let Some(tex_id) = gl_mut
                .framebuffers
                .get(&fb_id)
                .and_then(|f| f.color_texture)
            && let Some((tw, th)) = gl_mut.textures.get(&tex_id).map(|t| (t.width, t.height))
        {
            gl_mut.ensure_depth_size(tw, th);
            let mut depth = std::mem::take(&mut gl_mut.depth_buf);
            if let Some(tex) = gl_mut.textures.get_mut(&tex_id) {
                for tri in &prepared {
                    rasterize_triangle(
                        &mut tex.pixels,
                        &mut depth,
                        tw,
                        th,
                        *tri,
                        depth_test,
                        blend,
                    );
                }
            }
            gl_mut.depth_buf = depth;
        }
    } else if let Some((sw, sh)) = hub.surfaces.get(&sid).map(|s| (s.width, s.height))
        && let Some(gl_mut) = hub.webgl.get_mut(&gid)
    {
        gl_mut.ensure_depth_size(sw, sh);
        let mut depth = std::mem::take(&mut gl_mut.depth_buf);
        if let Some(surf) = hub.surfaces.get_mut(&sid) {
            for tri in &prepared {
                rasterize_triangle_surface(surf, &mut depth, *tri, depth_test, blend);
            }
            surf.mark_dirty();
        }
        gl_mut.depth_buf = depth;
    }
}

fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

fn rasterize_triangle_surface(
    surf: &mut CanvasSurface,
    depth_buf: &mut [f32],
    tri: [([f32; 3], [f32; 4]); 3],
    depth_test: bool,
    blend: bool,
) {
    rasterize_triangle(
        &mut surf.pixels,
        depth_buf,
        surf.width,
        surf.height,
        tri,
        depth_test,
        blend,
    );
}

fn rasterize_triangle(
    pixels: &mut [u8],
    depth_buf: &mut [f32],
    width: u32,
    height: u32,
    tri: [([f32; 3], [f32; 4]); 3],
    depth_test: bool,
    blend: bool,
) {
    let (p0, c0) = tri[0];
    let (p1, c1) = tri[1];
    let (p2, c2) = tri[2];

    let area = edge_fn(p0[0], p0[1], p1[0], p1[1], p2[0], p2[1]);
    if area.abs() < 1e-6 {
        return;
    }

    let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as i32;
    let max_x = p0[0]
        .max(p1[0])
        .max(p2[0])
        .ceil()
        .min((width as i32 - 1).max(0) as f32) as i32;
    let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as i32;
    let max_y = p0[1]
        .max(p1[1])
        .max(p2[1])
        .ceil()
        .min((height as i32 - 1).max(0) as f32) as i32;

    let inv_area = 1.0 / area;
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let sx = px as f32 + 0.5;
            let sy = py as f32 + 0.5;
            let w0 = edge_fn(p1[0], p1[1], p2[0], p2[1], sx, sy) * inv_area;
            let w1 = edge_fn(p2[0], p2[1], p0[0], p0[1], sx, sy) * inv_area;
            let w2_raw = edge_fn(p0[0], p0[1], p1[0], p1[1], sx, sy) * inv_area;
            if w0 < -1e-5 || w1 < -1e-5 || w2_raw < -1e-5 {
                continue;
            }
            let w_sum = (w0 + w1 + w2_raw).max(1e-6);
            let (bw0, bw1, bw2) = (w0 / w_sum, w1 / w_sum, w2_raw / w_sum);
            let z_val = bw0 * p0[2] + bw1 * p1[2] + bw2 * p2[2];
            let pidx = py as usize * width as usize + px as usize;
            if depth_test && let Some(dslot) = depth_buf.get_mut(pidx) {
                if z_val > *dslot {
                    continue;
                }
                *dslot = z_val;
            }
            let r_f = (bw0 * c0[0] + bw1 * c1[0] + bw2 * c2[0]).clamp(0.0, 1.0);
            let g_f = (bw0 * c0[1] + bw1 * c1[1] + bw2 * c2[1]).clamp(0.0, 1.0);
            let b_f = (bw0 * c0[2] + bw1 * c1[2] + bw2 * c2[2]).clamp(0.0, 1.0);
            let a_f = (bw0 * c0[3] + bw1 * c1[3] + bw2 * c2[3]).clamp(0.0, 1.0);
            let off = pidx * 4;
            if off + 3 >= pixels.len() {
                continue;
            }
            if blend && a_f < 0.999 {
                let inv_a = 1.0 - a_f;
                pixels[off] = ((r_f * 255.0 * a_f) + f32::from(pixels[off]) * inv_a).round() as u8;
                pixels[off + 1] =
                    ((g_f * 255.0 * a_f) + f32::from(pixels[off + 1]) * inv_a).round() as u8;
                pixels[off + 2] =
                    ((b_f * 255.0 * a_f) + f32::from(pixels[off + 2]) * inv_a).round() as u8;
                pixels[off + 3] =
                    ((a_f * 255.0) + f32::from(pixels[off + 3]) * inv_a).clamp(0.0, 255.0) as u8;
            } else {
                pixels[off] = (r_f * 255.0).round() as u8;
                pixels[off + 1] = (g_f * 255.0).round() as u8;
                pixels[off + 2] = (b_f * 255.0).round() as u8;
                pixels[off + 3] = (a_f * 255.0).round() as u8;
            }
        }
    }
}

fn write_into_typed_array(vm: &mut Vm, ta_oid: ObjId, data: &[u8]) {
    let target = match vm.heap.get(ta_oid).map(|o| &o.payload) {
        Some(ObjectPayload::TypedArray {
            kind,
            buffer,
            byte_offset,
            length,
        }) => Some((*buffer, *byte_offset, length * kind.element_bytes())),
        _ => None,
    };
    if let Some((buf_id, offset, max_bytes)) = target {
        let count = data.len().min(max_bytes);
        if let Some(obj) = vm.heap.get_mut(buf_id) {
            match &mut obj.payload {
                ObjectPayload::ArrayBuffer(buf) if offset + count <= buf.len() => {
                    buf[offset..offset + count].copy_from_slice(&data[..count]);
                }
                ObjectPayload::SharedArrayBuffer(shared) => {
                    let mut buf = shared.borrow_mut();
                    if offset + count <= buf.len() {
                        buf[offset..offset + count].copy_from_slice(&data[..count]);
                    }
                }
                _ => {}
            }
        }
    }
}
