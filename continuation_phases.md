# VELO-WEB — FAZ 2–12 DETAYLI UYGULAMA VE DEVAM REHBERİ

Bu dosya, `prompt.md` ile başlatılan **Faz 1** tamamlandıktan sonra kodlama ajanına **her aşamada tek tek** verilecek derin teknik uygulama şartnamelerini içerir. Her fazı başlatırken ajana şu komutu ve ilgili faz bloğunu ver:

> `ENGINE_STATE.json` dosyasını oku, önceki fazların `cargo test --workspace` ile geçtiğini doğrula ve aşağıdaki **FAZ X** şartnamesini eksiksiz uygula.

## FAZ 2: `velo_style` (CSS3/4 + Bloom Filter) VE `velo_layout` (BFC/IFC/Flex/Grid/DirectWrite)

### 2.1 `velo_style` Uygulama Detayları

* **Tokenizer & Parser (`css_syntax.rs`):**

  * CSS Syntax Module Level 3 durum makinesi (`Ident`, `Function`, `AtKeyword`, `Hash`, `String`, `Url`, `Number`, `Percentage`, `Dimension`, `Delim`).

  * `@media` (width/height/prefers-color-scheme/prefers-reduced-motion/hover/pointer), `@supports`, `@layer` (isimsiz ve isimli katman sırası), `@keyframes`, `@font-face`, `@import`, CSS Nesting (`&`).

* **Hızlı Seçici Motoru (`selector.rs`, `bloom.rs`):**

  * Her DOM düğümü için atalarının tag, ID ve class hash'lerini tutan **64-bit Ancestor Bloom Filter** (yanlış negatif 0, eşleşmeyen kuralları O(1)'de ele).

  * Kural kovaları (`RuleSet`): `by_id`, `by_class`, `by_tag`, `universal`. Sağdan sola eşleştirme.

  * Seçiciler: `:hover`, `:active`, `:focus`, `:focus-visible`, `:focus-within`, `:checked`, `:disabled`, `:empty`, `:nth-child(An+B of S)`, `:not()`, `:is()`, `:where()`, `:has()`, `[attr=val i/s]`, `::before`, `::after`.

* **Cascade, Değişkenler ve Invalidation (`cascade.rs`, `values.rs`):**

  * Öncelik sırası: Origin → `@layer` → `!important` → Specificity `(id, class/attr/pseudo, tag)` → Source Order.

  * `--custom-property` ve `var(--name, fallback)` çözümü (döngü tespiti dahil — döngü varsa `guaranteed-invalid`).

  * Değer çözümleyici: `calc()`, `min()`, `max()`, `clamp()`, `px`/`rem`/`em`/`vw`/`vh`/`dvh`/`%`, renk uzayları (`rgb`, `hsl`, `oklch`, `color-mix()`).

  * `ComputedStyle` yapısını `Arc<InheritedStyle>` + `Arc<ResetStyle>` şeklinde Copy-on-Write paylaşarak DOM başına bellek tüketimini minimize et.

### 2.2 `velo_layout` Uygulama Detayları

* **Box Tree (`box_tree.rs`):** Flat Tree'den `LayoutBox` ağacı üret (`display: none` atla, `contents` çocukları yükselt, anonim block/inline kutuları oluştur, `::before`/`::after` ekle).

* **Formatting Contexts:**

  * **BFC (`block.rs`):** Margin collapsing (komşu kardeş, ilk/son çocuk, boş blok), `box-sizing: border-box | content-box`, `float: left | right` + `clear`.

  * **IFC (`inline.rs`):** Unicode BiDi (**UAX #9**) + Line Breaking (**UAX #14**), satır kutusu (`LineBox`) oluşturma, `text-align`, `vertical-align`, `white-space`, `word-break`, `overflow-wrap`, `text-overflow: ellipsis`, `-webkit-line-clamp`.

  * **Flexbox (`flex.rs`):** Ana/çapraz eksen çözümleme, `flex-grow`/`shrink`/`basis`, `flex-wrap`, `order`, `gap`, `justify-content`, `align-items`/`align-content`/`align-self`, çok geçişli intrinsic boyutlandırma.

  * **CSS Grid (`grid.rs`):** Açık/örtük track boyutlandırma, `fr`, `minmax()`, `repeat(auto-fill/auto-fit)`, `grid-template-areas`, `dense` otomatik yerleştirme ve `subgrid`.

  * **Table (`table.rs`):** `fixed` ve `auto` sütun genişliği, `colspan`/`rowspan`, `border-collapse`.

* **Konumlandırma, DirectWrite ve Hit-Testing:**

  * `relative`, `absolute`, `fixed`, `sticky` (en yakın scrollport sınırına kilitlenme), `aspect-ratio`, `z-index` stacking context ağacı.

  * Windows **DirectWrite** (`IDWriteFactory` + `IDWriteTextAnalyzer`) ile OpenType shaping, Türkçe/emoji font fallback ve `@font-face` WOFF2/TTF yükleme.

  * Piksel koordinatından `NodeId` döndüren `hit_test(x, y)` (stacking context ters sırası, `pointer-events: none`, `overflow: hidden` kırpma ve `transform` ters matrisi dahil).

### 2.3 Faz 2 Zorunlu Geçit

* Cascade/specificity/`@layer`/`var()` döngü koruması birim testleri %100 geçer.

* Flexbox, CSS Grid, margin collapsing, float, sticky ve hit-test geometri testleri %100 geçer.

* DirectWrite Türkçe/emoji metin ölçüm testi geçer; `ENGINE_STATE.json` güncellenir.

## FAZ 3: `velo_paint` (GPU KOMPOZİTÖR) VE `velo_runtime` (`traits.rs` KÖPRÜSÜ)

### 3.1 `velo_paint` Uygulama Detayları

* **Display List (`display_list.rs`):** Layout ağacından düzleştirilmiş çizim komutları (`FillRect`, `RoundedRect`, `Border`, `BoxShadow`, `LinearGradient`, `RadialGradient`, `TextRun`, `Image`, `PushClip`, `PopClip`, `PushLayer(opacity, transform, filter)`, `PopLayer`).

* **Dirty-Rect & Layer Compositor (`compositor.rs`):**

  * Değişmeyen düğümleri yeniden rasterize etme; `transform`, `opacity`, `will-change`, `<video>`, `<canvas>` ve kaydırılabilir alanları ayrı GPU katmanlarına terfi ettir.

  * D3D11 / Direct2D / WGPU backend ile GPU çizimi + headless testler için deterministik CPU/software rasterizer modu (pixel-diff testleri için).

* **Görsel Dekoderler & LRU Doku Önbelleği (`images.rs`):**

  * PNG, JPEG, animasyonlu GIF, WebP, AVIF, BMP, ICO ve temel SVG 2 rasterizasyonu.

  * Üst bellek limitli (ör. 2–4 GB RAM sistemde 64 MB) LRU GPU texture cache; görünür alandan çıkan görseller otomatik tahliye edilir.

### 3.2 `velo_runtime` ve Velo Entegrasyonu

* Tek süreçli başlangıç boru hattı: `navigate(url)` → `velo_net` → `velo_dom` → `velo_style` → `velo_layout` → `velo_paint`.

* `crates/engine/src/traits.rs` içindeki motor trait'ini `VeloNativeEngine` olarak implemente et (`--engine=velo-native` bayrağıyla seçilebilir).

* Fare tıklaması (`hit_test` → `<a href>` gezinme), tekerlek kaydırma (`scrollTop`/`scrollLeft`), pencere yeniden boyutlandırma (`relayout` + `repaint`) ve geri/ileri geçmiş yığını.

### 3.3 Faz 3 Zorunlu Geçit

* Lokal HTML+CSS Grid+Flex+PNG/WebP/SVG test sayfası headless rasterizer ile çizilip beklenen piksel bölgeleriyle (pixel-diff) doğrulanır.

* Link tıklama, scroll ve `VeloNativeEngine` entegrasyon testleri `cargo test --workspace` ile %100 geçer.

## FAZ 4: `velo_js` (ECMA-2024+ BYTECODE VM, SHAPES/IC, GC) VE WEBIDL KÖPRÜSÜ

### 4.1 `velo_js` Çekirdek Mimarisi

* **Değer Temsili (`value.rs`):** 64-bit **NaN-Boxing** (`f64`, `i32`, `bool`, `null`, `undefined`, `ObjectPtr`, `StringPtr`, `SymbolId`, `BigIntPtr`).

* **Lexer & Parser (`parser.rs`):** Tam ECMA-2024 sözdizimi, strict/sloppy mode, ASI (Automatic Semicolon Insertion), Annex B web uyumluluğu.

* **Bytecode Compiler & Register/Stack VM (`compiler.rs`, `vm.rs`):**

  * Closures & upvalues, `this` bağlama kuralları, `class` + `#private` alan/metotlar + `super`/`extends`, destructuring, rest/spread, `?.`, `??`, `for..of`, `for await..of`, Generators, Async Generators, `async`/`await`, `Promise` (tüm combinator'lar), `Proxy`/`Reflect`, `Symbol`, `BigInt`, `Map`/`Set`/`WeakMap`/`WeakSet`/`WeakRef`, `ArrayBuffer`/`TypedArray`/`DataView`, `JSON`, `eval`/`Function`.

  * **ES Modules (`module.rs`):** `import`/`export`/`import()`, `import.meta`, `<script type="importmap">`, döngüsel modül grafiği.

  * **RegExp (`regexp.rs`):** `u`/`v` Unicode modu, named groups, lookbehind (`(?<=...)`/`(?<!...)`), `s`/`y`/`d` bayrakları, `\p{...}` Unicode property escapes.

  * **Intl (`intl.rs`):** `ICU4X` (saf Rust) tabanlı `DateTimeFormat`, `NumberFormat`, `Collator`, `PluralRules`, `RelativeTimeFormat`, `Segmenter`.

* **Shapes, IC ve GC (`gc.rs`, `shape.rs`):**

  * Nesne özellik geçişleri için **Hidden Classes (Shapes)** + Monomorphic/Polymorphic **Inline Cache (IC)**.

  * **Generational + Incremental Mark-Sweep-Compact GC** (yazma bariyerleri, düşük duraklama, bellek baskısında zorunlu GC).

### 4.2 WebIDL Köprüsü ve HTML5 Event Loop

* Prosedürel makro / trait tabanlı WebIDL bağlayıcı: `EventTarget → Node → Element → HTMLElement` prototype zinciri, overload çözümü, getter/setter, `[SameObject]`.

* HTML5 Event Loop: Macrotask kuyrukları → her görev sonrası **Microtask Checkpoint** (`Promise.then`, `queueMicrotask`) → VSync `requestAnimationFrame` → Layout & Paint.

### 4.3 Faz 4 Zorunlu Geçit

* `velo_conformance` içinde Test262 dil çekirdeği alt kümesi (closures, classes, promises, proxy, modules, regexp) %100 geçer.

* Event Loop görev sırası ve JS ile DOM manipülasyonu (`createElement`, `querySelector`, `addEventListener`, `style`) testleri geçer.

## FAZ 5: WEB COMPONENTS (SHADOW DOM, CUSTOM ELEMENTS), GÖZLEMCİLER VE `contenteditable`

### 5.1 Shadow DOM v1 & Custom Elements v1 (YouTube Polymer Temeli)

* `Element.attachShadow({ mode: "open" | "closed", delegatesFocus, slotAssignment })` ve Declarative Shadow DOM (`<template shadowrootmode="...">`).

* `<slot>` adlandırılmış/varsayılan dağıtım algoritması, `assignedNodes()`, `assignedElements()`, `slotchange` olayı ve Flat Tree güncellemesi.

* Shadow DOM event retargeting ve `event.composedPath()` (closed shadow root sızdırmazlığı dahil).

* `customElements.define`/`get`/`whenDefined`/`upgrade` + `[CEReactions]` yığını (`connectedCallback`, `disconnectedCallback`, `adoptedCallback`, `attributeChangedCallback`, `observedAttributes`), `ElementInternals`.

* `velo_style`: `:host`, `:host()`, `:host-context()`, `::slotted()`, `::part()` ve `ShadowRoot.adoptedStyleSheets`.

### 5.2 Gözlemciler, Formlar ve `contenteditable` (WhatsApp Web / Discord Temeli)

* `MutationObserver` (`childList`, `attributes`, `characterData`, `subtree`, `attributeOldValue` — microtask checkpoint teslimi).

* `ResizeObserver` ve `IntersectionObserver` (render döngüsüne bağlı asenkron teslim).

* Tüm HTML5 form elemanları (`<input>`, `<textarea>`, `<select>`, `<form>`, `FormData`, Constraint Validation).

* Tam **`contenteditable="true"`**: caret/seçim (`Selection`/`Range`), Windows IME (`compositionstart`/`update`/`end`), `beforeinput`/`input`, `ClipboardEvent` (HTML/plain text/dosya yapıştırma), undo/redo.

### 5.3 Faz 5 Zorunlu Geçit

* Shadow DOM slot dağıtımı, event retargeting, Custom Elements yaşam döngüsü, `MutationObserver`/`IntersectionObserver` ve `contenteditable` Türkçe IME/clipboard testleri %100 geçer.

## FAZ 6: `velo_webapi` ÇEKİRDEĞİ (FETCH+STREAMS, INDEXEDDB, WEBCRYPTO, WEBSOCKETS, WORKERS)

### 6.1 Uygulama Detayları

* **Ağ & Akış:** `fetch()` + `Headers`/`Request`/`Response` + `Streams API` (`ReadableStream`, `WritableStream`, `TransformStream`, `CompressionStream`) + `AbortController` + `XMLHttpRequest` + `History`/`Navigation` SPA API.

* **Gerçek Zamanlı:** `velo_net` üzerinden RFC 6455 `WebSocket` (`ws://`/`wss://`, fragmentation, ping/pong, `permessage-deflate`, binary/text) ve `EventSource` (SSE).

* **IndexedDB 3.0 (SQLite WAL üzerinde):** `IDBFactory`, `IDBDatabase`, `IDBTransaction` (`readonly`/`readwrite`/`versionchange`), `IDBObjectStore`, `IDBIndex`, `IDBCursor`, `IDBKeyRange`, binary key sıralaması ve `Structured Clone` serileştirmesi.

* **Web Crypto API (`crypto.subtle`):** AES-GCM, AES-CBC, AES-CTR, AES-KW, RSA-OAEP/PSS/PKCS1, ECDSA/ECDH (P-256/384/521), Ed25519/X25519, HMAC, SHA-1/256/384/512, HKDF, PBKDF2, JWK/PKCS8/SPKI/raw.

* **Workers & Service Workers:** Dedicated/Shared Web Workers (Transferable `ArrayBuffer`/`MessagePort`), Service Worker kayıt/kurulum/aktivasyon/`FetchEvent.respondWith`, `Cache API`, `localStorage`/`sessionStorage`, `BroadcastChannel`.

### 6.2 Faz 6 Zorunlu Geçit

* IndexedDB transaction/index/cursor, WebCrypto E2EE anahtar türetme/şifreleme, WebSocket binary/text echo, Worker `postMessage` ve Service Worker `FetchEvent` testleri %100 geçer.

## FAZ 7: `velo_wasm` (WASM 2.0 + SIMD128 + THREADS) VE `velo_js` x86_64 BASELINE JIT

### 7.1 `velo_wasm` Uygulama Detayları

* Wasm 2.0 ikili dekoder + doğrulayıcı + x86_64 tek geçişli JIT/AOT derleyici.

* `VirtualAlloc` korumalı lineer bellek (guard pages ile sıfır sınır-kontrolü maliyeti).

* Multi-value, Bulk Memory, Reference Types, **SIMD128**, **Threads/Atomics** (`SharedArrayBuffer`), Tail Calls, Exception Handling.

* JS `WebAssembly.compile/compileStreaming/instantiate/instantiateStreaming/Module/Instance/Memory/Table/Global`.

### 7.2 `velo_js` x86_64 Baseline JIT

* Sıcak fonksiyon ve döngüler (invocation/back-edge sayacı eşiği sonrası) için x86_64 Windows ABI uyumlu Baseline JIT kod üretici.

* Inline Cache (Shape kontrolü) hızlı yolu + beklenmeyen tip/değişimde güvenli **deoptimization** (bytecode çerçevesine dönüş).

### 7.3 Faz 7 Zorunlu Geçit

* Wasm 2.0 + SIMD128 + SharedArrayBuffer testleri ve JS Baseline JIT doğruluk + deopt + hızlanma benchmark testleri %100 geçer.

## FAZ 8: `velo_media` (`<video>`, TAM MSE, fMP4/WebM DEMUXER, DXVA HW DECODE, WASAPI, ZERO-COPY)

### 8.1 Uygulama Detayları

* **`HTMLMediaElement`:** Tam durum makinesi (`readyState`, `networkState`), `play()` Promise, `pause()`, `currentTime`, `duration`, `buffered`/`seekable` (`TimeRanges`), `volume`, `muted`, `playbackRate`, WebVTT `<track>` altyazı çizimi, tüm standart medya olayları.

* **Tam MSE:** `MediaSource`, `URL.createObjectURL(mediaSource)`, `isTypeSupported(mime)`, `SourceBuffer` (`appendBuffer`, `remove`, `abort`, `segments`/`sequence`, `timestampOffset`, `appendWindowStart/End`).

  * **Coded Frame Processing & Ring-Buffer Eviction:** Bellek tavanı aşıldığında oynatılmış eski GOP segmentlerini otomatik tahliye et (uzun yayınlarda RAM sabit kalır).

* **Saf Rust Demuxer'lar:** ISO-BMFF/fMP4 (`ftyp`/`moov`/`sidx`/`moof`/`mdat`/`trun`/`tfdt`/`pssh`), WebM/Matroska (`EBML`/`Tracks`/`Cluster`/`SimpleBlock`), Ogg, MP3, WAV, FLAC.

* **Windows Donanım Çözücü & Ses Çıkışı:**

  * Windows **Media Foundation Transform (MFT)** + **D3D11 DXVA2** üzerinden H.264, HEVC, VP9, AV1 ve AAC/Opus donanım decode (donanım yoksa yazılım fallback).

  * **WASAPI** düşük gecikmeli ses çıkışı + **Audio-Master A/V Senkronizasyon Saati** (±25 ms tolerans, geciken kare atlama, seek anında anında flush + keyframe arama).

  * `velo_paint` üzerinde **Zero-Copy `ID3D11Texture2D` (NV12/P010 → BGRA shader)** video katmanı.

* **EME:** `requestMediaKeySystemAccess`, `MediaKeys`, `MediaKeySession`, ClearKey CDM + CENC (`cenc`/`cbcs`) + `CdmAdapter`.

### 8.2 Faz 8 Zorunlu Geçit

* Lokal fMP4 ve WebM MSE akışında 1080p60 video donanım destekli, sesli, A/V senkronlu, seek/pause/kalite değişimi ve sabit RAM tavanıyla kesintisiz oynar.

## FAZ 9: GRAFİK, SES VE GERÇEK ZAMANLI İLETİŞİM (`Canvas 2D`, `WebGL 1/2`, `WebGPU`, `WebAudio`, `WebRTC`, `WebAuthn`)

### 9.1 Uygulama Detayları

* **Canvas 2D & `OffscreenCanvas`:** GPU hızlandırmalı path/transform/gradient/pattern/text, `getImageData`/`putImageData`, `toDataURL`/`toBlob`.

* **WebGL 1.0 & 2.0:** GLSL ES 1.00/3.00 → HLSL/WGSL çevirici + D3D11/WGPU backend.

* **WebGPU:** `navigator.gpu` (`GPUAdapter`, `GPUDevice`, `GPUBuffer`, `GPUTexture`, WGSL compute/render pipeline).

* **Web Audio API:** `AudioContext`, `OfflineAudioContext`, `AudioWorklet`, düğüm grafiği (Gain, BiquadFilter, Analyser, Compressor, MediaElementAudioSource).

* **WebRTC:** `RTCPeerConnection`, SDP, ICE (STUN/TURN), DTLS-SRTP, `RTCDataChannel`, `getUserMedia`/`getDisplayMedia` (Windows Media Foundation kamera/mikrofon).

* **WebAuthn:** Windows `webauthn.dll` (Windows Hello / FIDO2) köprüsü.

### 9.2 Faz 9 Zorunlu Geçit

* Canvas 2D çizim/QR, WebGL2 shader frame, WebAudio grafiği ve WebRTC loopback DataChannel/MediaStream testleri %100 geçer.

## FAZ 10: `velo_security` & `velo_runtime` — ÇOK SÜREÇLİLİK, SANDBOX, SITE ISOLATION VE OAUTH/3DS

### 10.1 Uygulama Detayları

* **Süreç Ayrımı:** Browser Process, Network Process, GPU/Compositor Process ve Site-Isolated Renderer süreçleri.

* **Windows Sandbox & IPC:** Renderer süreçleri için **AppContainer / Restricted Token + Job Object**; Shared-Memory Ring Buffer + Named Pipe IPC.

* **OAuth / 3D Secure & Gezinme:** `window.open()`, `window.opener`, `postMessage(data, targetOrigin)`, cross-origin `iframe` (`sandbox` attribute), `COOP`/`COEP` süreç değişimi, `bfcache`.

* **Dayanıklılık:** Çöken renderer süreci yalnızca ilgili sekmeyi etkiler; tek tıkla yeniden başlatılır.

### 10.2 Faz 10 Zorunlu Geçit

* Cross-origin iframe izolasyonu, yapay renderer çökmesinde ana sürecin ayakta kalması, OAuth pop-up + `window.opener.postMessage` akışı ve sandbox yetki kısıtı testleri %100 geçer.

## FAZ 11: GERÇEK DÜNYA SİTE DOĞRULAMA VE UYUMLULUK SERTLEŞTİRMESİ (`velo_conformance`)

### 11.1 Hedef Doğrulama Matrisi

Kayıtlı (replay) ve canlı oturumlarda tespit edilen her uyumluluk hatasını siteye özel hack yazmadan ilgili standart modülünde (`velo_dom`/`velo_style`/`velo_js`/`velo_webapi`/`velo_media`) düzelt:

1. **YouTube:** Ana sayfa, arama, kanal, izleme sayfası (Polymer/Shadow DOM/Custom Elements), 1080p60/4K MSE donanım video oynatma, ses, seek, kalite değişimi, yorumlar, koyu tema.

2. **WhatsApp Web:** QR kod Canvas/DOM çizimi, `wss://` bağlantısı, WebCrypto E2EE el sıkışması, IndexedDB mesaj yükleme, Wasm modülleri, `contenteditable` mesaj yazma/gönderme, medya görüntüleme.

3. **Discord / GitHub / X / Gmail / Banka OAuth:** SPA yönlendirme, WebSocket/Workers, OAuth pop-up, Canvas/WebGL, dosya yükleme ve form doğrulama.

### 11.2 Faz 11 Zorunlu Geçit

* `velo_conformance` canlı/kayıtlı doğrulama matrisinde tüm hedef siteler ölümcül konsol hatası olmadan açılır ve temel kullanıcı akışları çalışır.

## FAZ 12: PERFORMANS, BELLEK SIKIŞTIRMA VE VELO `v2.0` ENTEGRASYONU

### 12.1 Uygulama Detayları

* **2–4 GB RAM / 2 Çekirdek Bellek Disiplini:** Velo'nun `GlobalMemoryStatusEx` bellek basıncı sinyaline bağlı olarak pasif sekmelerde zorunlu `velo_js` GC + GPU doku/MSE tampon tahliyesi → dondurma → Hard Discard (`0 MB` + video saniyesi korumalı lazy restore).

* **Sıcak Yol Profilleme:** Style invalidation, Flexbox/Grid layout, JS IC/JIT ve IPC kopya maliyetlerinin profillenip sıkılaştırılması.

* **Velo Entegrasyonu:** `crates/engine/src/traits.rs` üzerinden `velo-web` motorunun varsayılan/seçilebilir motor olarak bağlanması.

### 12.2 Final Doğrulama Kapısı

* `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` ve `cargo build --release` hatasız geçer.

* `ENGINE_STATE.json` ve `ENGINE_ROADMAP.md` %100 tamamlandı olarak güncellenir; RAM/CPU/FPS telemetri raporu üretilir.