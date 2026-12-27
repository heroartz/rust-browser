//! Web Audio API (`AudioContext`, `OfflineAudioContext`, `AudioBuffer`, `AudioBufferSourceNode`,
//! `OscillatorNode`, `GainNode`, `BiquadFilterNode`, `AnalyserNode`,
//! `MediaElementAudioSourceNode`) with real Float32 DSP graph rendering and `velo-media` WASAPI
//! output sink integration.

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    def_global_host_ctor, def_host_fn, get_prop_str, get_prop_val, set_prop_str, set_prop_val,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::rc::Rc;
use velo_js::event_loop::{new_pending_promise, resolve_promise};
use velo_js::heap::{ObjectPayload, TypedArrayKind};
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_media::{AudioPcmBuffer, AudioSink, open_audio_sink};

#[derive(Debug, Clone)]
struct AudioBufferData {
    length: usize,
    channels: Vec<Rc<RefCell<Vec<u8>>>>, // little-endian f32 bytes shared zero-copy with Float32Array
}

impl AudioBufferData {
    fn new(num_channels: usize, length: usize) -> Self {
        let ch_count = num_channels.clamp(1, 8);
        let channels = (0..ch_count)
            .map(|_| Rc::new(RefCell::new(vec![0_u8; length * 4])))
            .collect();
        Self { length, channels }
    }

    fn read_channel_f32(&self, ch: usize) -> Vec<f32> {
        let Some(buf) = self.channels.get(ch) else {
            return vec![0.0; self.length];
        };
        let bytes = buf.borrow();
        let mut out = Vec::with_capacity(self.length);
        for chunk in bytes.as_chunks::<4>().0 {
            out.push(f32::from_le_bytes(*chunk));
        }
        out
    }

    fn write_channel_f32(&self, ch: usize, samples: &[f32]) {
        if let Some(buf) = self.channels.get(ch) {
            let mut bytes = buf.borrow_mut();
            let count = samples.len().min(self.length);
            for (idx, &sample) in samples.iter().take(count).enumerate() {
                bytes[idx * 4..idx * 4 + 4].copy_from_slice(&sample.to_le_bytes());
            }
        }
    }
}

#[derive(Debug, Clone)]
enum AudioNodeKind {
    Destination,
    Oscillator {
        osc_type: String,
        frequency: f64,
        detune: f64,
        start_time: Option<f64>,
        stop_time: Option<f64>,
    },
    BufferSource {
        buffer_id: Option<i32>,
        looping: bool,
        playback_rate: f64,
        start_time: Option<f64>,
        stop_time: Option<f64>,
    },
    Gain {
        gain: f64,
    },
    BiquadFilter {
        filter_type: String,
        frequency: f64,
        q_factor: f64,
        gain_db: f64,
    },
    Analyser {
        fft_size: usize,
        last_time_domain: Vec<f32>,
    },
    MediaElementSource {
        element_obj: Option<ObjId>,
    },
}

struct AudioNodeData {
    ctx_id: i32,
    kind: AudioNodeKind,
    inputs: Vec<i32>,
    outputs: Vec<i32>,
    js_obj: ObjId,
}

struct AudioContextData {
    sample_rate: f64,
    channels: usize,
    offline_length: Option<usize>,
    destination_node: i32,
    sink: Option<Box<dyn AudioSink>>,
    state: String,
    current_time: f64,
}

/// Host state for all `AudioContext`, `OfflineAudioContext`, `AudioBuffer`, and `AudioNode`s.
pub struct WebAudioHub {
    next_id: i32,
    prefer_hardware: bool,
    contexts: HashMap<i32, AudioContextData>,
    nodes: HashMap<i32, AudioNodeData>,
    buffers: HashMap<i32, AudioBufferData>,
    ctx_proto: ObjId,
    offline_proto: ObjId,
    node_proto: ObjId,
    buf_proto: ObjId,
}

impl WebAudioHub {
    fn alloc_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        roots.push(self.ctx_proto);
        roots.push(self.offline_proto);
        roots.push(self.node_proto);
        roots.push(self.buf_proto);
        for node in self.nodes.values() {
            roots.push(node.js_obj);
            if let AudioNodeKind::MediaElementSource {
                element_obj: Some(el),
            } = node.kind
            {
                roots.push(el);
            }
        }
    }

    fn render_node(
        &mut self,
        node_id: i32,
        num_channels: usize,
        num_frames: usize,
        sample_rate: f64,
        memo: &mut HashMap<i32, Vec<Vec<f32>>>,
        visiting: &mut Vec<i32>,
    ) -> Vec<Vec<f32>> {
        if let Some(cached) = memo.get(&node_id) {
            return cached.clone();
        }
        if visiting.contains(&node_id) {
            return vec![vec![0.0_f32; num_frames]; num_channels];
        }
        visiting.push(node_id);

        let (kind, inputs) = if let Some(n) = self.nodes.get(&node_id) {
            (n.kind.clone(), n.inputs.clone())
        } else {
            let _ = visiting.pop();
            return vec![vec![0.0_f32; num_frames]; num_channels];
        };

        // Sum all connected upstream inputs
        let mut mixed = vec![vec![0.0_f32; num_frames]; num_channels];
        for src_id in inputs {
            let src_buf = self.render_node(
                src_id,
                num_channels,
                num_frames,
                sample_rate,
                memo,
                visiting,
            );
            for (ch, out_ch) in mixed.iter_mut().enumerate() {
                let in_ch = &src_buf[ch.min(src_buf.len().saturating_sub(1))];
                for (dst, &val) in out_ch.iter_mut().zip(in_ch.iter()) {
                    *dst += val;
                }
            }
        }

        match kind {
            AudioNodeKind::Oscillator {
                osc_type,
                frequency,
                detune,
                start_time,
                stop_time,
            } => {
                if let Some(start_s) = start_time {
                    let eff_freq = frequency * (detune / 1200.0).exp2();
                    let start_idx = (start_s.max(0.0) * sample_rate).round() as usize;
                    let stop_idx = stop_time.map_or(num_frames, |t| {
                        ((t.max(0.0) * sample_rate).round() as usize).min(num_frames)
                    });
                    for frame in start_idx.min(num_frames)..stop_idx {
                        let phase = ((frame - start_idx) as f64 * eff_freq / sample_rate) % 1.0;
                        let sample = match osc_type.as_str() {
                            "square" => {
                                if phase < 0.5 {
                                    1.0_f32
                                } else {
                                    -1.0_f32
                                }
                            }
                            "sawtooth" => (2.0 * phase - 1.0) as f32,
                            "triangle" => (4.0 * (phase - 0.5).abs() - 1.0) as f32,
                            _ => (phase * TAU).sin() as f32,
                        };
                        for ch_vec in &mut mixed {
                            ch_vec[frame] += sample;
                        }
                    }
                }
            }
            AudioNodeKind::BufferSource {
                buffer_id,
                looping,
                playback_rate,
                start_time,
                stop_time,
            } => {
                if let (Some(bid), Some(start_s)) = (buffer_id, start_time)
                    && let Some(buf) = self.buffers.get(&bid)
                {
                    let src_channels: Vec<Vec<f32>> = (0..buf.channels.len())
                        .map(|c| buf.read_channel_f32(c))
                        .collect();
                    let src_len = buf.length;
                    let start_idx = (start_s.max(0.0) * sample_rate).round() as usize;
                    let stop_idx = stop_time.map_or(num_frames, |t| {
                        ((t.max(0.0) * sample_rate).round() as usize).min(num_frames)
                    });
                    if src_len > 0 && !src_channels.is_empty() {
                        let rate = playback_rate.max(0.01);
                        for frame in start_idx.min(num_frames)..stop_idx {
                            let src_pos = ((frame - start_idx) as f64 * rate) as usize;
                            let idx = if looping {
                                src_pos % src_len
                            } else if src_pos < src_len {
                                src_pos
                            } else {
                                break;
                            };
                            for (ch, out_ch) in mixed.iter_mut().enumerate() {
                                let src = &src_channels[ch.min(src_channels.len() - 1)];
                                out_ch[frame] += src[idx];
                            }
                        }
                    }
                }
            }
            AudioNodeKind::Gain { gain } => {
                let g = gain as f32;
                for ch_vec in &mut mixed {
                    for s in ch_vec.iter_mut() {
                        *s *= g;
                    }
                }
            }
            AudioNodeKind::BiquadFilter {
                filter_type,
                frequency,
                q_factor,
                gain_db,
            } => {
                let coeffs = compute_biquad_coeffs(
                    &filter_type,
                    frequency,
                    q_factor.max(0.001),
                    gain_db,
                    sample_rate,
                );
                for ch_vec in &mut mixed {
                    apply_biquad(ch_vec, coeffs);
                }
            }
            AudioNodeKind::Analyser { .. } => {
                if let Some(first_ch) = mixed.first().cloned()
                    && let Some(node) = self.nodes.get_mut(&node_id)
                    && let AudioNodeKind::Analyser {
                        last_time_domain, ..
                    } = &mut node.kind
                {
                    *last_time_domain = first_ch;
                }
            }
            AudioNodeKind::Destination | AudioNodeKind::MediaElementSource { .. } => {}
        }

        let _ = visiting.pop();
        memo.insert(node_id, mixed.clone());
        mixed
    }
}

/// Standard RBJ Audio EQ biquad filter coefficients `[b0, b1, b2, a1, a2]` normalized by `a0`.
fn compute_biquad_coeffs(
    filter_type: &str,
    freq: f64,
    q_val: f64,
    gain_db: f64,
    sample_rate: f64,
) -> [f64; 5] {
    let clamped_f = freq.clamp(10.0, sample_rate * 0.45);
    let omega = TAU * clamped_f / sample_rate;
    let cos_w = omega.cos();
    let alpha = omega.sin() / (2.0 * q_val.max(0.001));
    let amp = 10.0_f64.powf(gain_db / 40.0);

    let (b0, b1, b2, a0, a1, a2) = match filter_type {
        "highpass" => (
            f64::midpoint(1.0, cos_w),
            -(1.0 + cos_w),
            f64::midpoint(1.0, cos_w),
            1.0 + alpha,
            -2.0 * cos_w,
            1.0 - alpha,
        ),
        "bandpass" => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w, 1.0 - alpha),
        "peaking" => (
            1.0 + alpha * amp,
            -2.0 * cos_w,
            1.0 - alpha * amp,
            1.0 + alpha / amp,
            -2.0 * cos_w,
            1.0 - alpha / amp,
        ),
        _ => (
            // Default lowpass
            (1.0 - cos_w) * 0.5,
            1.0 - cos_w,
            (1.0 - cos_w) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w,
            1.0 - alpha,
        ),
    };
    let inv_a0 = 1.0 / a0;
    [
        b0 * inv_a0,
        b1 * inv_a0,
        b2 * inv_a0,
        a1 * inv_a0,
        a2 * inv_a0,
    ]
}

fn apply_biquad(samples: &mut [f32], coeffs: [f64; 5]) {
    let [b0, b1, b2, a1, a2] = coeffs;
    let mut x1 = 0.0_f64;
    let mut x2 = 0.0_f64;
    let mut y1 = 0.0_f64;
    let mut y2 = 0.0_f64;
    for sample in samples.iter_mut() {
        let x0 = f64::from(*sample);
        let y0 = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        x2 = x1;
        x1 = x0;
        y2 = y1;
        y1 = y0;
        *sample = y0 as f32;
    }
}

fn alloc_audio_param(vm: &mut Vm, default_value: f64) -> ObjId {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "value", JsVal::from_f64(default_value));
    set_prop_val(vm, obj, "defaultValue", JsVal::from_f64(default_value));
    def_host_fn(
        vm,
        obj,
        "setValueAtTime",
        vec![],
        Rc::new(|vm, this, args| {
            if let Some(oid) = this.as_obj() {
                let v = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                set_prop_val(vm, oid, "value", JsVal::from_f64(v));
            }
            Ok(this)
        }),
    );
    def_host_fn(
        vm,
        obj,
        "linearRampToValueAtTime",
        vec![],
        Rc::new(|vm, this, args| {
            if let Some(oid) = this.as_obj() {
                let v = vm.to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)));
                set_prop_val(vm, oid, "value", JsVal::from_f64(v));
            }
            Ok(this)
        }),
    );
    obj
}

fn read_param_value(vm: &mut Vm, node_obj: ObjId, param_name: &str, fallback: f64) -> f64 {
    get_prop_val(vm, node_obj, param_name)
        .and_then(JsVal::as_obj)
        .and_then(|p| get_prop_val(vm, p, "value"))
        .map_or(fallback, |v| vm.to_number(v))
}

fn sync_all_nodes_from_js(vm: &mut Vm, hub: &mut WebAudioHub, ctx_id: i32) {
    let ids: Vec<(i32, ObjId)> = hub
        .nodes
        .iter()
        .filter(|(_, n)| n.ctx_id == ctx_id)
        .map(|(&id, n)| (id, n.js_obj))
        .collect();
    for (nid, obj) in ids {
        let kind_snap = hub.nodes.get(&nid).map(|n| n.kind.clone());
        let Some(mut kind) = kind_snap else {
            continue;
        };
        match &mut kind {
            AudioNodeKind::Oscillator {
                osc_type,
                frequency,
                detune,
                ..
            } => {
                if let Some(ty) = get_prop_str(vm, obj, "type") {
                    *osc_type = ty;
                }
                *frequency = read_param_value(vm, obj, "frequency", *frequency);
                *detune = read_param_value(vm, obj, "detune", *detune);
            }
            AudioNodeKind::BufferSource {
                buffer_id,
                looping,
                playback_rate,
                ..
            } => {
                if let Some(b_oid) = get_prop_val(vm, obj, "buffer").and_then(JsVal::as_obj) {
                    *buffer_id = get_prop_val(vm, b_oid, "__velo_abuf_id").and_then(JsVal::as_i32);
                }
                if let Some(lv) = get_prop_val(vm, obj, "loop") {
                    *looping = vm.is_truthy(lv);
                }
                *playback_rate = read_param_value(vm, obj, "playbackRate", *playback_rate);
            }
            AudioNodeKind::Gain { gain } => {
                *gain = read_param_value(vm, obj, "gain", *gain);
            }
            AudioNodeKind::BiquadFilter {
                filter_type,
                frequency,
                q_factor,
                gain_db,
            } => {
                if let Some(ty) = get_prop_str(vm, obj, "type") {
                    *filter_type = ty;
                }
                *frequency = read_param_value(vm, obj, "frequency", *frequency);
                *q_factor = read_param_value(vm, obj, "Q", *q_factor);
                *gain_db = read_param_value(vm, obj, "gain", *gain_db);
            }
            AudioNodeKind::Analyser { fft_size, .. } => {
                if let Some(fv) = get_prop_val(vm, obj, "fftSize") {
                    let sz = (vm.to_number(fv) as usize).clamp(32, 32768);
                    *fft_size = sz;
                }
            }
            AudioNodeKind::Destination | AudioNodeKind::MediaElementSource { .. } => {}
        }
        if let Some(node) = hub.nodes.get_mut(&nid) {
            node.kind = kind;
        }
    }
}

fn alloc_audio_buffer_js(
    vm: &mut Vm,
    hub: &Rc<RefCell<WebAudioHub>>,
    num_channels: usize,
    length: usize,
    sample_rate: f64,
) -> (i32, ObjId) {
    let (bid, proto) = {
        let mut st = hub.borrow_mut();
        let bid = st.alloc_id();
        st.buffers
            .insert(bid, AudioBufferData::new(num_channels, length));
        (bid, st.buf_proto)
    };
    let obj = vm.heap.alloc_plain(Some(proto));
    set_prop_val(vm, obj, "__velo_abuf_id", JsVal::from_i32(bid));
    set_prop_val(
        vm,
        obj,
        "numberOfChannels",
        JsVal::from_i32(num_channels.clamp(1, 8) as i32),
    );
    set_prop_val(vm, obj, "length", JsVal::from_i32(length as i32));
    set_prop_val(vm, obj, "sampleRate", JsVal::from_f64(sample_rate));
    set_prop_val(
        vm,
        obj,
        "duration",
        JsVal::from_f64(length as f64 / sample_rate.max(1.0)),
    );
    (bid, obj)
}

/// Installs `AudioContext`, `OfflineAudioContext`, `AudioBuffer`, and all Web Audio node factories.
pub fn install_web_audio(vm: &mut Vm, prefer_hardware: bool) -> Rc<RefCell<WebAudioHub>> {
    let ctx_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let offline_proto = vm.heap.alloc_plain(Some(ctx_proto));
    let node_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let buf_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    let hub = Rc::new(RefCell::new(WebAudioHub {
        next_id: 0,
        prefer_hardware,
        contexts: HashMap::new(),
        nodes: HashMap::new(),
        buffers: HashMap::new(),
        ctx_proto,
        offline_proto,
        node_proto,
        buf_proto,
    }));

    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    // AudioBuffer.prototype: getChannelData / copyToChannel / copyFromChannel
    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        buf_proto,
        "getChannelData",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Err(VmError::TypeError(String::from("invalid AudioBuffer")));
            };
            let Some(bid) = get_prop_val(vm, oid, "__velo_abuf_id").and_then(JsVal::as_i32) else {
                return Err(VmError::TypeError(String::from("invalid AudioBuffer")));
            };
            let ch = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let (shared, len) = {
                let st = h.borrow();
                let buf = st
                    .buffers
                    .get(&bid)
                    .ok_or_else(|| VmError::TypeError(String::from("AudioBuffer disposed")))?;
                let chan = buf.channels.get(ch).ok_or_else(|| {
                    VmError::RangeError(String::from("channel index out of range"))
                })?;
                (Rc::clone(chan), buf.length)
            };
            let sab = vm.heap.alloc(
                Some(vm.arraybuffer_proto),
                ObjectPayload::SharedArrayBuffer(shared),
            );
            let f32_arr = vm.heap.alloc(
                Some(vm.typedarray_proto),
                ObjectPayload::TypedArray {
                    kind: TypedArrayKind::Float32,
                    buffer: sab,
                    byte_offset: 0,
                    length: len,
                },
            );
            Ok(JsVal::from_obj(f32_arr))
        }),
    );

    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        buf_proto,
        "copyToChannel",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(bid) = get_prop_val(vm, oid, "__velo_abuf_id").and_then(JsVal::as_i32) else {
                return Ok(JsVal::UNDEFINED);
            };
            let src_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let ch = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let items = vm.collect_iterable(src_val).unwrap_or_default();
            let floats: Vec<f32> = items.into_iter().map(|v| vm.to_number(v) as f32).collect();
            if let Some(buf) = h.borrow().buffers.get(&bid) {
                buf.write_channel_f32(ch, &floats);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        buf_proto,
        "copyFromChannel",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(bid) = get_prop_val(vm, oid, "__velo_abuf_id").and_then(JsVal::as_i32) else {
                return Ok(JsVal::UNDEFINED);
            };
            let dst_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let ch = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0) as usize;
            let samples = h
                .borrow()
                .buffers
                .get(&bid)
                .map(|b| b.read_channel_f32(ch))
                .unwrap_or_default();
            for (idx, sample) in samples.into_iter().enumerate() {
                let _ = vm.set_index(
                    dst_val,
                    JsVal::from_i32(idx as i32),
                    JsVal::from_f64(f64::from(sample)),
                );
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(&hub);
    let _ = def_global_host_ctor(
        vm,
        "AudioBuffer",
        buf_proto,
        vec![buf_proto],
        Rc::new(move |vm, _this, args| {
            let opts = args.first().copied().and_then(JsVal::as_obj);
            let ch = opts
                .and_then(|o| get_prop_val(vm, o, "numberOfChannels"))
                .map_or(1, |v| vm.to_number(v).max(1.0) as usize);
            let len = opts
                .and_then(|o| get_prop_val(vm, o, "length"))
                .map_or(1, |v| vm.to_number(v).max(1.0) as usize);
            let sr = opts
                .and_then(|o| get_prop_val(vm, o, "sampleRate"))
                .map_or(44_100.0, |v| vm.to_number(v).max(8000.0));
            let (_, obj) = alloc_audio_buffer_js(vm, &h, ch, len, sr);
            Ok(JsVal::from_obj(obj))
        }),
    );

    // AudioNode.prototype: connect / disconnect
    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        node_proto,
        "connect",
        vec![],
        Rc::new(move |vm, this, args| {
            let (Some(src_oid), Some(dst_oid)) =
                (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
            else {
                return Ok(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            };
            let (Some(src_id), Some(dst_id)) = (
                get_prop_val(vm, src_oid, "__velo_anode_id").and_then(JsVal::as_i32),
                get_prop_val(vm, dst_oid, "__velo_anode_id").and_then(JsVal::as_i32),
            ) else {
                return Ok(JsVal::from_obj(dst_oid));
            };
            let mut st = h.borrow_mut();
            if let Some(src) = st.nodes.get_mut(&src_id)
                && !src.outputs.contains(&dst_id)
            {
                src.outputs.push(dst_id);
            }
            if let Some(dst) = st.nodes.get_mut(&dst_id)
                && !dst.inputs.contains(&src_id)
            {
                dst.inputs.push(src_id);
            }
            Ok(JsVal::from_obj(dst_oid))
        }),
    );

    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        node_proto,
        "disconnect",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some(src_oid) = this.as_obj()
                && let Some(src_id) =
                    get_prop_val(vm, src_oid, "__velo_anode_id").and_then(JsVal::as_i32)
            {
                let mut st = h.borrow_mut();
                let targets = st
                    .nodes
                    .get_mut(&src_id)
                    .map(|n| std::mem::take(&mut n.outputs))
                    .unwrap_or_default();
                for dst_id in targets {
                    if let Some(dst) = st.nodes.get_mut(&dst_id) {
                        dst.inputs.retain(|&id| id != src_id);
                    }
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // BaseAudioContext.prototype methods
    install_audio_context_methods(vm, ctx_proto, &hub);

    // OfflineAudioContext.prototype.startRendering()
    let h = Rc::clone(&hub);
    def_host_fn(
        vm,
        offline_proto,
        "startRendering",
        vec![],
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            let Some(oid) = this.as_obj() else {
                resolve_promise(vm, promise, JsVal::NULL);
                return Ok(JsVal::from_obj(promise));
            };
            let Some(ctx_id) = get_prop_val(vm, oid, "__velo_actx_id").and_then(JsVal::as_i32)
            else {
                resolve_promise(vm, promise, JsVal::NULL);
                return Ok(JsVal::from_obj(promise));
            };

            let (channels, length, sample_rate, rendered) = {
                let mut st = h.borrow_mut();
                sync_all_nodes_from_js(vm, &mut st, ctx_id);
                let Some((ch, len, sr, dest)) = st.contexts.get(&ctx_id).map(|c| {
                    (
                        c.channels,
                        c.offline_length.unwrap_or(1024),
                        c.sample_rate,
                        c.destination_node,
                    )
                }) else {
                    resolve_promise(vm, promise, JsVal::NULL);
                    return Ok(JsVal::from_obj(promise));
                };
                let mut memo = HashMap::new();
                let mut visiting = Vec::new();
                let rendered = st.render_node(dest, ch, len, sr, &mut memo, &mut visiting);
                if let Some(ctx) = st.contexts.get_mut(&ctx_id) {
                    ctx.state = String::from("closed");
                    ctx.current_time = len as f64 / sr.max(1.0);
                }
                (ch, len, sr, rendered)
            };

            let (out_bid, out_obj) = alloc_audio_buffer_js(vm, &h, channels, length, sample_rate);
            if let Some(buf) = h.borrow().buffers.get(&out_bid) {
                for (ch, samples) in rendered.iter().enumerate() {
                    buf.write_channel_f32(ch, samples);
                }
            }
            set_prop_str(vm, oid, "state", "closed");
            resolve_promise(vm, promise, JsVal::from_obj(out_obj));
            Ok(JsVal::from_obj(promise))
        }),
    );

    // Constructors: AudioContext & OfflineAudioContext
    let h = Rc::clone(&hub);
    let _ = def_global_host_ctor(
        vm,
        "AudioContext",
        ctx_proto,
        vec![ctx_proto],
        Rc::new(move |vm, _this, args| {
            let sr = args
                .first()
                .copied()
                .and_then(JsVal::as_obj)
                .and_then(|o| get_prop_val(vm, o, "sampleRate"))
                .map_or(48_000.0, |v| vm.to_number(v).clamp(8000.0, 192_000.0));
            let obj = create_audio_context_obj(vm, &h, ctx_proto, 2, None, sr);
            Ok(JsVal::from_obj(obj))
        }),
    );

    let h = Rc::clone(&hub);
    let _ = def_global_host_ctor(
        vm,
        "OfflineAudioContext",
        offline_proto,
        vec![offline_proto],
        Rc::new(move |vm, _this, args| {
            let ch = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(2)))
                .clamp(1.0, 8.0) as usize;
            let len = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1024)))
                .clamp(1.0, 4_800_000.0) as usize;
            let sr = vm
                .to_number(args.get(2).copied().unwrap_or(JsVal::from_f64(44_100.0)))
                .clamp(8000.0, 192_000.0);
            let obj = create_audio_context_obj(vm, &h, offline_proto, ch, Some(len), sr);
            set_prop_val(vm, obj, "length", JsVal::from_i32(len as i32));
            Ok(JsVal::from_obj(obj))
        }),
    );

    hub
}

fn create_audio_context_obj(
    vm: &mut Vm,
    hub: &Rc<RefCell<WebAudioHub>>,
    proto: ObjId,
    channels: usize,
    offline_length: Option<usize>,
    sample_rate: f64,
) -> ObjId {
    let dest_proto = hub.borrow().node_proto;
    let dest_obj = vm.heap.alloc_plain(Some(dest_proto));
    let (ctx_id, dest_id) = {
        let mut st = hub.borrow_mut();
        let ctx_id = st.alloc_id();
        let dest_id = st.alloc_id();
        let sink = if offline_length.is_none() {
            Some(open_audio_sink(st.prefer_hardware))
        } else {
            None
        };
        st.nodes.insert(
            dest_id,
            AudioNodeData {
                ctx_id,
                kind: AudioNodeKind::Destination,
                inputs: Vec::new(),
                outputs: Vec::new(),
                js_obj: dest_obj,
            },
        );
        st.contexts.insert(
            ctx_id,
            AudioContextData {
                sample_rate,
                channels,
                offline_length,
                destination_node: dest_id,
                sink,
                state: String::from("running"),
                current_time: 0.0,
            },
        );
        (ctx_id, dest_id)
    };
    set_prop_val(vm, dest_obj, "__velo_anode_id", JsVal::from_i32(dest_id));
    set_prop_val(
        vm,
        dest_obj,
        "maxChannelCount",
        JsVal::from_i32(channels as i32),
    );

    let obj = vm.heap.alloc_plain(Some(proto));
    set_prop_val(vm, obj, "__velo_actx_id", JsVal::from_i32(ctx_id));
    set_prop_val(vm, obj, "destination", JsVal::from_obj(dest_obj));
    set_prop_val(vm, obj, "sampleRate", JsVal::from_f64(sample_rate));
    set_prop_val(vm, obj, "currentTime", JsVal::from_f64(0.0));
    set_prop_str(vm, obj, "state", "running");
    obj
}

fn install_audio_context_methods(vm: &mut Vm, proto: ObjId, hub: &Rc<RefCell<WebAudioHub>>) {
    // createBuffer(channels, length, sampleRate)
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createBuffer",
        vec![],
        Rc::new(move |vm, _this, args| {
            let ch = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 8.0) as usize;
            let len = vm
                .to_number(args.get(1).copied().unwrap_or(JsVal::from_i32(1)))
                .clamp(1.0, 4_800_000.0) as usize;
            let sr = vm
                .to_number(args.get(2).copied().unwrap_or(JsVal::from_f64(44_100.0)))
                .clamp(8000.0, 192_000.0);
            let (_, obj) = alloc_audio_buffer_js(vm, &h, ch, len, sr);
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createOscillator()
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createOscillator",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::Oscillator {
                            osc_type: String::from("sine"),
                            frequency: 440.0,
                            detune: 0.0,
                            start_time: None,
                            stop_time: None,
                        },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            set_prop_str(vm, obj, "type", "sine");
            let freq_p = alloc_audio_param(vm, 440.0);
            let det_p = alloc_audio_param(vm, 0.0);
            set_prop_val(vm, obj, "frequency", JsVal::from_obj(freq_p));
            set_prop_val(vm, obj, "detune", JsVal::from_obj(det_p));
            attach_scheduled_source_methods(vm, obj, nid, &h);
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createBufferSource()
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createBufferSource",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::BufferSource {
                            buffer_id: None,
                            looping: false,
                            playback_rate: 1.0,
                            start_time: None,
                            stop_time: None,
                        },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            set_prop_val(vm, obj, "buffer", JsVal::NULL);
            set_prop_val(vm, obj, "loop", JsVal::FALSE);
            let rate_p = alloc_audio_param(vm, 1.0);
            set_prop_val(vm, obj, "playbackRate", JsVal::from_obj(rate_p));
            attach_scheduled_source_methods(vm, obj, nid, &h);
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createGain()
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createGain",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::Gain { gain: 1.0 },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            let gain_p = alloc_audio_param(vm, 1.0);
            set_prop_val(vm, obj, "gain", JsVal::from_obj(gain_p));
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createBiquadFilter()
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createBiquadFilter",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::BiquadFilter {
                            filter_type: String::from("lowpass"),
                            frequency: 350.0,
                            q_factor: 1.0,
                            gain_db: 0.0,
                        },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            set_prop_str(vm, obj, "type", "lowpass");
            let freq_p = alloc_audio_param(vm, 350.0);
            let q_p = alloc_audio_param(vm, 1.0);
            let gain_p = alloc_audio_param(vm, 0.0);
            set_prop_val(vm, obj, "frequency", JsVal::from_obj(freq_p));
            set_prop_val(vm, obj, "Q", JsVal::from_obj(q_p));
            set_prop_val(vm, obj, "gain", JsVal::from_obj(gain_p));
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createAnalyser()
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createAnalyser",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::Analyser {
                            fft_size: 2048,
                            last_time_domain: Vec::new(),
                        },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            set_prop_val(vm, obj, "fftSize", JsVal::from_i32(2048));
            set_prop_val(vm, obj, "frequencyBinCount", JsVal::from_i32(1024));

            let h_td = Rc::clone(&h);
            def_host_fn(
                vm,
                obj,
                "getFloatTimeDomainData",
                vec![],
                Rc::new(move |vm, _this, args| {
                    let dst = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    let samples = h_td
                        .borrow()
                        .nodes
                        .get(&nid)
                        .and_then(|n| match &n.kind {
                            AudioNodeKind::Analyser {
                                last_time_domain, ..
                            } => Some(last_time_domain.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    for (idx, sample) in samples.into_iter().enumerate() {
                        let _ = vm.set_index(
                            dst,
                            JsVal::from_i32(idx as i32),
                            JsVal::from_f64(f64::from(sample)),
                        );
                    }
                    Ok(JsVal::UNDEFINED)
                }),
            );

            let h_btd = Rc::clone(&h);
            def_host_fn(
                vm,
                obj,
                "getByteTimeDomainData",
                vec![],
                Rc::new(move |vm, _this, args| {
                    let dst = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    let samples = h_btd
                        .borrow()
                        .nodes
                        .get(&nid)
                        .and_then(|n| match &n.kind {
                            AudioNodeKind::Analyser {
                                last_time_domain, ..
                            } => Some(last_time_domain.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    for (idx, sample) in samples.into_iter().enumerate() {
                        let byte =
                            ((sample.clamp(-1.0, 1.0) * 128.0) + 128.0).clamp(0.0, 255.0) as i32;
                        let _ =
                            vm.set_index(dst, JsVal::from_i32(idx as i32), JsVal::from_i32(byte));
                    }
                    Ok(JsVal::UNDEFINED)
                }),
            );

            let h_bfd = Rc::clone(&h);
            def_host_fn(
                vm,
                obj,
                "getByteFrequencyData",
                vec![],
                Rc::new(move |vm, _this, args| {
                    let dst = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    let samples = h_bfd
                        .borrow()
                        .nodes
                        .get(&nid)
                        .and_then(|n| match &n.kind {
                            AudioNodeKind::Analyser {
                                last_time_domain, ..
                            } => Some(last_time_domain.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    let rms = if samples.is_empty() {
                        0.0_f32
                    } else {
                        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
                        (sum_sq / samples.len() as f32).sqrt()
                    };
                    let mag = (rms * 255.0).clamp(0.0, 255.0) as i32;
                    let _ = vm.set_index(dst, JsVal::from_i32(0), JsVal::from_i32(mag));
                    Ok(JsVal::UNDEFINED)
                }),
            );
            Ok(JsVal::from_obj(obj))
        }),
    );

    // createMediaElementSource(mediaElement)
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "createMediaElementSource",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(ctx_id) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_actx_id"))
                .and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from("invalid AudioContext")));
            };
            let el_obj = args.first().copied().and_then(JsVal::as_obj);
            let nproto = h.borrow().node_proto;
            let obj = vm.heap.alloc_plain(Some(nproto));
            let nid = {
                let mut st = h.borrow_mut();
                let nid = st.alloc_id();
                st.nodes.insert(
                    nid,
                    AudioNodeData {
                        ctx_id,
                        kind: AudioNodeKind::MediaElementSource {
                            element_obj: el_obj,
                        },
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        js_obj: obj,
                    },
                );
                nid
            };
            set_prop_val(vm, obj, "__velo_anode_id", JsVal::from_i32(nid));
            if let Some(el) = el_obj {
                set_prop_val(vm, obj, "mediaElement", JsVal::from_obj(el));
            }
            Ok(JsVal::from_obj(obj))
        }),
    );

    // resume / suspend / close (live AudioContext -> WASAPI sink control)
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "resume",
        vec![],
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            if let Some(oid) = this.as_obj()
                && let Some(ctx_id) =
                    get_prop_val(vm, oid, "__velo_actx_id").and_then(JsVal::as_i32)
            {
                let mut st = h.borrow_mut();
                sync_all_nodes_from_js(vm, &mut st, ctx_id);
                if let Some((ch, sr, dest)) = st
                    .contexts
                    .get(&ctx_id)
                    .filter(|c| c.offline_length.is_none())
                    .map(|c| (c.channels, c.sample_rate, c.destination_node))
                {
                    let mut memo = HashMap::new();
                    let mut visiting = Vec::new();
                    let block = st.render_node(dest, ch, 256, sr, &mut memo, &mut visiting);
                    let mut interleaved = Vec::with_capacity(256 * ch);
                    for frame in 0..256 {
                        for chan in &block {
                            interleaved.push(chan[frame]);
                        }
                    }
                    if let Some(ctx) = st.contexts.get_mut(&ctx_id) {
                        ctx.state = String::from("running");
                        if let Some(sink) = &mut ctx.sink {
                            sink.play();
                            let _ = sink.write_pcm(&AudioPcmBuffer {
                                sample_rate: sr as u32,
                                channels: ch as u16,
                                samples: interleaved,
                                pts: ctx.current_time,
                            });
                        }
                    }
                }
                set_prop_str(vm, oid, "state", "running");
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "suspend",
        vec![],
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            if let Some(oid) = this.as_obj()
                && let Some(ctx_id) =
                    get_prop_val(vm, oid, "__velo_actx_id").and_then(JsVal::as_i32)
                && let Some(ctx) = h.borrow_mut().contexts.get_mut(&ctx_id)
            {
                ctx.state = String::from("suspended");
                if let Some(sink) = &mut ctx.sink {
                    sink.pause();
                }
                set_prop_str(vm, oid, "state", "suspended");
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        proto,
        "close",
        vec![],
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            if let Some(oid) = this.as_obj()
                && let Some(ctx_id) =
                    get_prop_val(vm, oid, "__velo_actx_id").and_then(JsVal::as_i32)
                && let Some(ctx) = h.borrow_mut().contexts.get_mut(&ctx_id)
            {
                ctx.state = String::from("closed");
                if let Some(sink) = &mut ctx.sink {
                    sink.pause();
                }
                set_prop_str(vm, oid, "state", "closed");
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );
}

fn attach_scheduled_source_methods(
    vm: &mut Vm,
    obj: ObjId,
    nid: i32,
    hub: &Rc<RefCell<WebAudioHub>>,
) {
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        obj,
        "start",
        vec![],
        Rc::new(move |vm, _this, args| {
            let when = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0);
            if let Some(node) = h.borrow_mut().nodes.get_mut(&nid) {
                match &mut node.kind {
                    AudioNodeKind::Oscillator { start_time, .. }
                    | AudioNodeKind::BufferSource { start_time, .. } => *start_time = Some(when),
                    _ => {}
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        obj,
        "stop",
        vec![],
        Rc::new(move |vm, _this, args| {
            let when = vm
                .to_number(args.first().copied().unwrap_or(JsVal::from_i32(0)))
                .max(0.0);
            if let Some(node) = h.borrow_mut().nodes.get_mut(&nid) {
                match &mut node.kind {
                    AudioNodeKind::Oscillator { stop_time, .. }
                    | AudioNodeKind::BufferSource { stop_time, .. } => *stop_time = Some(when),
                    _ => {}
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );
}
