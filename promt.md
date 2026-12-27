# VELO-WEB — SIFIRDAN TAM STANDARTLI SAF RUST WEB TARAYICI MOTORU MASTER PROMPTU

## (Hedef: YouTube, WhatsApp Web, Discord, Bankacılık/OAuth, WebGL/Wasm ve Tüm Modern Web — Sıfır WebView2 / Chromium / Gecko / WebKit / Servo)

Mevcut `velo-*` Rust workspace'i içinde (`crates/velo_web/`), hiçbir harici tarayıcı motorunu (WebView2, CEF, Chromium, Blink, V8, Gecko, SpiderMonkey, WebKit, JSC, Servo) sarmalamadan **sıfırdan, saf Rust tabanlı, çok süreçli, tam standartlı bir web tarayıcı motoru (`velo-web`)** inşa et ve bunu `crates/engine/src/traits.rs` motor arayüzüne bağla.

## BÖLÜM 1: DEĞİŞMEZ MÜHENDİSLİK KURALLARI (İHLAL EDİLEMEZ)

1. **Sıfır Wrapper / Sıfır Kestirme:** Arka planda hiçbir kapalı veya hazır web motoru, headless tarayıcı, HTML kazıyıcı (scraper), Invidious/Piped proxy veya `yt-dlp` benzeri siteye özel hile kullanma. Her site (YouTube, WhatsApp Web, Discord, Gmail, X, Figma, e-Devlet, bankalar) yalnızca genel amaçlı WHATWG / W3C / ECMA-262 / IETF / Khronos standartları üzerinden çalışacaktır.

2. **Sıfır Sahte Stub:** İmplemente edilmemiş hiçbir fonksiyona sessizce `Ok(())`, boş dizi veya sahte değer döndürüp "tamamlandı" işaretleme. Eksik her nokta açıkça `todo!("velo-web::<module>::<spec>")` ile işaretlenecek ve `ENGINE_STATE.json` + `ENGINE_ROADMAP.md` içinde `"status": "pending"` kalacaktır.

3. **Sıfır Bellek Sızıntısı ve Cache-Dostu Veri Yapıları:** DOM, CSS ve Layout ağaçlarında `Rc<RefCell<T>>` döngüsü kullanma. Arena / generational index (`SlotMap` / `Vec<Node>` + `NodeId(u32)`), string interning (atom tablosu), düzleştirilmiş dizi yerleşimleri (SoA/AoS) ve sınırlı LRU önbellekleri kullan.

4. **Süreç ve Güvenlik İzolasyonu:** Renderer, Network ve GPU/Compositor süreçleri ayrı işletim sistemi süreçleri olarak çalışır; aynı köken politikası (SOP) ve Site Isolation (COOP/COEP + site başına renderer süreci) çekirdekten zorunludur.

5. **Kendi Kendini Doğrulayan Faz Disiplini:** Bir fazın tüm birim, entegrasyon, standart uyumluluk (Test262 / WPT alt kümeleri) ve canlı hedef geçitleri `cargo test --workspace` ile %100 geçmeden bir sonraki faza geçme.

## BÖLÜM 2: 12 CRATE'LİK MOTOR MİMARİSİ (`crates/velo_web/`)

Kök `Cargo.toml` workspace'ine aşağıdaki 12 crate'i ekle; katman sınırlarını tek yönlü ve temiz tut:

```
crates/velo_web/
├── velo_net/         # DNS, TCP/QUIC, TLS 1.3, HTTP/1.1, HTTP/2, HTTP/3, WebSocket, SSE, Cookies, CORS, CSP, Cache, Range
├── velo_dom/         # Arena DOM, WHATWG HTML5 Tokenizer/TreeBuilder, XML/SVG/MathML, Shadow DOM v1, Custom Elements v1, Forms, contenteditable, Selection/Range
├── velo_style/       # CSS Syntax L3, Selectors L4 (Bloom filter, :has, :host, ::slotted), Cascade L5 (@layer, @scope), Custom Properties (@property, var()), Media/Container Queries, Animations, adoptedStyleSheets
├── velo_layout/      # Flat-Tree Box Gen, BFC/IFC, Floats, Flexbox, CSS Grid (subgrid dahil), Table, Sticky/Fixed/Abs, Stacking Contexts, Bidi/Shaping (DirectWrite/OpenType), WOFF2, Hit-Testing, Scroll
├── velo_paint/       # Retained Display List, Dirty-Rect Damage, GPU Layer Compositor (D3D11/WGPU), 2D Primitives, Filters/Masks/Blend, Image Decoders (PNG/JPG/GIF/WebP/AVIF/SVG), Zero-Copy Video Plane
├── velo_js/          # ECMA-2024+ Engine (Lexer, Parser, Bytecode VM, Shapes/IC, Generational+Incremental GC, x86_64 Baseline JIT, ESM, Async, Proxy, RegExp, Intl, Realms) + WebIDL Codegen/Bindings
├── velo_wasm/        # WebAssembly 2.0 + SIMD128 + Threads + Reference Types + Bulk Memory + x86_64 JIT/AOT + Linear Memory Guard Pages + JS API
├── velo_webapi/      # Event Loop, Fetch+Streams, XHR, URL/History/Navigation, Observers, IndexedDB (SQLite WAL), WebCrypto, Workers/ServiceWorkers, Canvas2D, WebGL 1/2, WebGPU, WebAudio, WebRTC, WebAuthn
├── velo_media/       # HTMLMediaElement, Full MSE (MediaSource/SourceBuffer + Eviction), Pure-Rust fMP4/WebM/Ogg/MP3 Demuxer, Windows MFT/D3D11 DXVA HW Decode, WASAPI A/V Sync, EME/CDM Interface
├── velo_security/    # Same-Origin Policy, Site Isolation, Windows AppContainer/JobObject Sandbox, Shared-Memory + Named-Pipe IPC, SRI, Mixed Content, Trusted Types, Adblock Hook
├── velo_runtime/     # Multi-Process Orchestrator (Browser/Network/GPU/Renderer), Browsing Context Groups (window.opener/OAuth/3DS), bfcache, DevTools Protocol, crates/engine/src/traits.rs Bridge
└── velo_conformance/ # Automated Test262 Runner, WPT Subset Runner, Acid2/Acid3, Pixel-Diff Harness, Live-Site Smoke Suite (YouTube, WhatsApp Web, Discord, GitHub, OAuth)

```

## BÖLÜM 3: KATMAN KATMAN TAM TEKNİK SPESİFİKASYON

### 3.1 `velo_net` — Modern Ağ ve Güvenlik Protokolleri

* **Taşıma & TLS:** Sistem DNS + DNS-over-HTTPS (DoH), bağlantı havuzlama (keep-alive), TLS 1.2/1.3 (`rustls` + Windows kök sertifika deposu entegrasyonu), ALPN (`h3`, `h2`, `http/1.1`).

* **HTTP Protokolleri:**

  * **HTTP/1.1:** Chunked transfer encoding, yönlendirmeler (`301/302/303/307/308`, döngü koruması).

  * **HTTP/2 (RFC 9113):** HPACK başlık sıkıştırma, tek bağlantı üzerinde çoklu akış (multiplexing), akış kontrolü (flow control), `RST_STREAM`, `GOAWAY`.

  * **HTTP/3 (RFC 9114):** QUIC + QPACK + 0-RTT/Alt-Svc yükseltmesi.

* **İçerik Kodlama & Akış:** `gzip`, `deflate`, `br` (Brotli), `zstd` akış çözücüleri; sıfır kopyalı chunked streaming; `Range: bytes=start-end` / `206 Partial Content` / `416` tam desteği.

* **Gerçek Zamanlı Protokoller:**

  * **WebSockets (RFC 6455):** `ws://` / `wss://`, frame fragmentation, ping/pong, `permessage-deflate`, binary (`ArrayBuffer`/`Blob`) ve text çerçeveleri.

  * **Server-Sent Events (`EventSource`):** `text/event-stream`, `Last-Event-ID` otomatik yeniden bağlanma.

* **Durum & Güvenlik Politikaları:**

  * **Cookie Jar (RFC 6265bis):** `Domain`, `Path`, `Expires`, `Max-Age`, `Secure`, `HttpOnly`, `SameSite=Lax|Strict|None`, `Partitioned` (CHIPS), kalıcı SQLite deposu + Gizli Mod için bellek içi izole jar.

  * **CORS & Fetch Metadata:** Preflight `OPTIONS`, `Access-Control-Allow-Origin/Methods/Headers/Credentials`, `Sec-Fetch-Site/Mode/Dest`, `Origin`, `Referer` / `Referrer-Policy`.

  * **CSP Level 3, HSTS, CORP, COOP, COEP, Mixed Content & SRI (`sha256`/`sha384`/`sha512`).**

  * **HTTP Disk & RAM Önbelleği:** `Cache-Control`, `ETag`/`If-None-Match`, `Last-Modified`/`If-Modified-Since`, `Vary`, kısmi (206) medya önbelleği.

  * **Adblock Kancası:** Her ağ isteği `velo_net` çıkışında mevcut `crates/adblock` motorundan geçer.

### 3.2 `velo_dom` — HTML5, Arena DOM, Web Components ve Zengin Metin Düzenleme

* **Arena DOM Çekirdeği:** `Document` içinde `Vec<NodeRecord>` + `NodeId(u32)` (`parent`, `first_child`, `last_child`, `prev_sibling`, `next_sibling`, `shadow_root`, `flags`, `rare_data_id`). Interned `Atom` (tag adı, nitelik adı, namespace: HTML/SVG/MathML).

* **WHATWG HTML5 Parser:** 80 durumlu tam Tokenizer + 23 insertion mode Tree Builder (**Adoption Agency**, **Foster Parenting**, `<script>` blocking/defer/async/module yürütme senkronizasyonu, `document.write`, `<template>`, `innerHTML`/`outerHTML`/`insertAdjacentHTML` fragment parsing, SVG & MathML foreign content). `DOMParser` & `XMLSerializer`.

* **Shadow DOM v1 & Slot Dağıtımı:** `attachShadow({ mode: "open" | "closed", delegatesFocus, slotAssignment })`, Declarative Shadow DOM (`<template shadowrootmode="...">`), `<slot>` dağıtımı (`assignedNodes`, `assignedElements`, `slotchange`), **Flat Tree (Composed Tree)** gezgin arayüzü.

* **Custom Elements v1:** `customElements.define`, `get`, `whenDefined`, `upgrade`, `[CEReactions]` kuyrukları (`connectedCallback`, `disconnectedCallback`, `adoptedCallback`, `attributeChangedCallback`, `observedAttributes`), `ElementInternals`.

* **Olaylar, Gözlemciler ve Seçim:** DOM Level 3 Event Dispatch (Capture → Target → Bubble, `passive`, `once`, `signal`, Shadow DOM event retargeting, `composedPath()`), `MutationObserver`, `Range`, `StaticRange`, `Selection`, `TreeWalker`, `NodeIterator`.

* **Formlar & `contenteditable`:** Tüm HTML5 form kontrolleri, `FormData`, Constraint Validation, tam `contenteditable="true"` (caret, Windows IME `compositionstart`/`update`/`end`, `beforeinput`/`input`, `ClipboardEvent` HTML/text/dosya, undo/redo, temel `execCommand`).

### 3.3 `velo_style` — CSS3/CSS4 Stilleme Motoru

* **Ayrıştırıcı (CSS Syntax Module L3):** Hata kurtarma, `@media`, `@supports`, `@keyframes`, `@font-face`, `@import`, `@layer`, `@scope`, `@container`, `@property`, CSS Nesting.

* **Seçici Eşleştirme (Selectors L4):** Sağdan sola eşleştirme + düğüm başına 64-bit ata **Bloom filtresi** + ID/class/tag kural kovaları; `:hover`, `:active`, `:focus`, `:focus-visible`, `:focus-within`, `:checked`, `:disabled`, `:nth-child(An+B of S)`, `:not()`, `:is()`, `:where()`, `:has()`, `[attr=val i/s]`, `::before`, `::after`, `::placeholder`, `::selection`, `:host`, `:host()`, `:host-context()`, `::slotted()`, `::part()`.

* **Cascade L5 & Değişkenler:** Origin + `@layer` + `!important` + specificity + kaynak sırası + kalıtım; `--*` & `var(--name, fallback)` + `@property`; `calc()`, `min()`, `max()`, `clamp()`, modern renk uzayları (`oklch`, `color-mix()`, `light-dark()`).

* **Constructable Stylesheets & Invalidation:** `new CSSStyleSheet()`, `adoptedStyleSheets` ve alt-ağaç tabanlı hızlı Style Invalidation Engine.

### 3.4 `velo_layout` — Tam Layout, Metin Şekillendirme ve Hit-Testing

* **Flat-Tree Box Tree:** Tüm `display` türleri, anonim kutular, `::before`/`::after`.

* **Formatting Contexts:** BFC (margin collapsing, floats/clear), IFC (Unicode BiDi **UAX #9**, Line Breaking **UAX #14**, `text-overflow: ellipsis`, `-webkit-line-clamp`), tam **Flexbox**, tam **CSS Grid (+ Subgrid)**, **Table Layout**.

* **Konumlandırma & Stacking:** `static | relative | absolute | fixed | sticky`, `aspect-ratio`, `overflow`, `scroll-snap`, `@container`, `z-index` stacking contexts.

* **Metin & Fontlar:** Windows **DirectWrite** + OpenType (`GSUB`/`GPOS`, değişken fontlar, renkli emoji), `@font-face` WOFF2/WOFF/TTF/OTF yükleyici, `document.fonts`.

* **Hit-Testing & Geometrik API'ler:** Transform/clip-path/pointer-events dikkate alan piksel → `NodeId` hit-test; `getBoundingClientRect`, `offset*`, `client*`, `scroll*`, `elementFromPoint`.

### 3.5 `velo_paint` — GPU Kompozitör ve Zero-Copy Video Yüzeyi

* **Display List & Layer Promotion:** `transform`, `opacity`, `will-change`, `<video>`, `<canvas>` ve kaydırılabilir katmanları ayrı GPU katmanlarına terfi ettirme; Dirty-Rect / Damage Tracking.

* **GPU Backend (Windows D3D11 / Direct2D / WGPU):** Yuvarlatılmış dikdörtgenler, kenarlıklar, `box-shadow`, `text-shadow`, gradyanlar, `clip-path`, `mask`, `mix-blend-mode`, `filter`, `backdrop-filter`.

* **Görsel Dekoderler & Bellek Yönetimi:** PNG, JPEG, animasyonlu GIF, WebP, AVIF, BMP, ICO, SVG 2; sistem RAM'ine uyarlanabilir üst limitli **LRU GPU Texture Cache**.

* **Zero-Copy Video Kompozisyonu:** `<video>` donanım çözücüsünden gelen `ID3D11Texture2D` (NV12/P010) yüzeylerini CPU'ya kopyalamadan doğrudan GPU YUV→RGB shader ile birleştirme.

### 3.6 `velo_js` — ECMA-2024+ JavaScript Motoru, JIT, GC ve WebIDL Köprüsü

* **Dil Desteği (ECMA-262 2024+):** UTF-16/Latin1 string, strict/sloppy, ASI, Annex B; Bytecode Compiler & VM (closures, classes, `#private`, ESM `import`/`export`/`import()`, `importmap`, `Promise`/`async`/`await`, Generators, `Proxy`/`Reflect`, `Symbol`, `BigInt`, `Map`/`Set`/`WeakMap`/`WeakSet`/`WeakRef`, `ArrayBuffer`/`SharedArrayBuffer`/`TypedArray`/`Atomics`, `RegExp` u/v/lookbehind/`\p{}`, `ICU4X` tabanlı `Intl`).

* **Performans & GC:** NaN-Boxing 64-bit `JsValue`, Hidden Classes (Shapes) + Inline Caching (IC), Generational + Incremental Mark-Sweep-Compact GC, **x86_64 Windows Baseline JIT** + deoptimization köprüsü.

* **WebIDL Köprüsü:** Prosedürel makro/tanımlayıcı WebIDL üreteci, prototype kalıtımı, overload çözümü, cross-origin güvenlik zarı.

### 3.7 `velo_wasm` — WebAssembly 2.0 Motoru

* Wasm Core 2.0 + Multi-value + Bulk Memory + Reference Types + **SIMD128** + **Threads/Atomics** + Tail Calls + Exception Handling.

* İkili dekoder + doğrulayıcı + x86_64 JIT/AOT (`VirtualAlloc` korumalı lineer bellek guard page'leri) + JS `WebAssembly.*` API'leri.

### 3.8 `velo_webapi` — Tam Modern Web API Seti

* **HTML5 Event Loop:** Macrotask → Microtask Checkpoint → VSync `requestAnimationFrame` → `ResizeObserver`/`IntersectionObserver` → Layout & Paint → `requestIdleCallback`.

* **Ağ & Akış:** `fetch()`, `Streams API`, `CompressionStream`, `XHR`, `AbortController`, `FormData`, `Blob`/`File`, `URL`/`URLPattern`, `TextEncoder`/`Decoder`, `structuredClone`.

* **Depolama:** `localStorage`/`sessionStorage`, **Tam IndexedDB 3.0 (SQLite WAL)**, `Cache API`, `OPFS`.

* **Kriptografi & Auth:** **Web Crypto API** (AES-GCM/CBC/CTR/KW, RSA-OAEP/PSS, ECDSA/ECDH, Ed25519/X25519, HMAC, SHA, HKDF, PBKDF2, JWK/PKCS8/SPKI) + **WebAuthn** (Windows `webauthn.dll`).

* **Paralellik & Çevrimdışı:** Dedicated/Shared **Web Workers** (Transferable), **Service Workers** (`FetchEvent`), `BroadcastChannel`, `MessageChannel`.

* **Grafik, Ses & İletişim:** `Canvas 2D` / `OffscreenCanvas`, `WebGL 1/2`, `WebGPU`, `Web Audio API`, `WebRTC` (ICE/DTLS-SRTP/DataChannel/MediaStream), `Fullscreen`, `Clipboard`, `Permissions`, `Notifications`, `Page Visibility`, `WakeLock`.

### 3.9 `velo_media` — `<video>`, MSE, Donanım Decode, WASAPI ve EME

* **`HTMLMediaElement`:** Tam durum makinesi, `TimeRanges`, WebVTT `<track>`, tüm medya olayları.

* **Tam MSE:** `MediaSource`, `SourceBuffer`, `appendBuffer`/`remove`/`abort`, `segments`/`sequence` modu, **Coded Frame Processing & Ring-Buffer Eviction**.

* **Saf Rust Demuxer'lar:** ISO-BMFF/fMP4 (`ftyp`/`moov`/`sidx`/`moof`/`mdat`/`pssh`), WebM/Matroska, Ogg, MP3, WAV, FLAC.

* **Windows Native Decode & Ses:** Windows **MFT + D3D11 DXVA2** (H.264, HEVC, VP9, AV1, AAC, Opus — donanım yoksa yazılım fallback) + **WASAPI** + **Audio-Master A/V Senkronizasyon Saati**.

* **EME:** `requestMediaKeySystemAccess`, `MediaKeys`, `MediaKeySession`, ClearKey CDM + CENC (`cenc`/`cbcs`) + `CdmAdapter` arayüzü.

### 3.10 `velo_security` & `velo_runtime` — Çok Süreçlilik, Sandbox, OAuth ve Velo Entegrasyonu

* **Çok Süreçlilik:** Browser, Network, GPU/Compositor ve Site-Isolated Renderer süreçleri; Windows **AppContainer / Restricted Token + Job Object** sandbox; Shared-Memory Ring Buffer + Named Pipe IPC.

* **OAuth / 3DS / Gezinme:** `window.open()`, `window.opener`, `postMessage`, cross-origin `iframe`, `COOP`/`COEP`, `bfcache`.

* **Velo Entegrasyonu:** `crates/engine/src/traits.rs` (`VeloNativeEngine`) + Velo 3 aşamalı bellek yaşam döngüsü (`LOW` + GC → Suspend → Hard Discard `0 MB` + video saniyesi korumalı lazy restore).

## BÖLÜM 4: 12 FAZLIK AYRINTILI UYGULAMA PLANI (HER AŞAMANIN DETAYLI GÖREVLERİ VE GEÇİTLERİ)

Kök dizinde `ENGINE_STATE.json` ve `ENGINE_ROADMAP.md` dosyalarını oluştur. Aşağıdaki 12 fazı sırasıyla, her fazın kendi geçit testini %100 geçirerek uygula:

### FAZ 1: Workspace İskeleti, `velo_net` Temeli ve `velo_dom` (Arena + HTML5 Parser)

* **Görevler:**

  1. 12 crate'in `Cargo.toml` ve temiz `src/lib.rs` iskeletlerini oluşturup kök workspace'e bağla.

  2. `velo_net`: `HttpClient`, DNS, TLS 1.2/1.3 (`rustls`), HTTP/1.1 + HTTP/2 (`h2`), gzip/deflate/brotli açıcı, redirect zinciri, `Range`/`206` akışı, RFC 6265 Cookie Jar, CORS preflight ve HTTP önbellek iskeleti.

  3. `velo_dom`: Arena `Document` + `NodeId(u32)` + `Atom` interner; tam WHATWG HTML5 Tokenizer + Tree Builder (adoption agency, foster parenting, `<template>`, `innerHTML`, SVG/MathML foreign content).

* **Zorunlu Geçit:** Yerel mock sunucu ile HTTP/1.1, HTTP/2, gzip/br, redirect, `206 Range`, cookie/CORS testleri ve 50+ HTML5 edge-case/bozuk etiket ayrıştırma testi `cargo test --workspace` ile %100 geçer.

### FAZ 2: `velo_style` (CSS3/4 + Bloom Filter + `var()`) ve `velo_layout` (BFC/IFC/Flex/Grid/DirectWrite)

* **Görevler:**

  1. `velo_style`: CSS3 tokenizer/parser, `@media`, `@supports`, `@layer`, `@keyframes`, `@font-face`; sağdan sola seçici eşleştirme + 64-bit ata Bloom filtresi; cascade, specificity, inheritance, `--custom-property`/`var()`, `calc()`/`min()`/`max()`/`clamp()`, `adoptedStyleSheets`.

  2. `velo_layout`: Flat-Tree Box Tree, BFC (margin collapsing, floats), IFC (UAX #9 BiDi, UAX #14 line breaking, ellipsis), tam Flexbox, tam CSS Grid (+ subgrid), Table, `sticky`/`fixed`/`absolute`, `aspect-ratio`, stacking contexts, Windows DirectWrite shaping + WOFF2/TTF yükleyici, hit-testing ve `getBoundingClientRect`.

* **Zorunlu Geçit:** CSS cascade/specificity/`var()`/`@layer` testleri, Flexbox/Grid/sticky kutu koordinat testleri, DirectWrite Türkçe/emoji metin ölçüm ve piksel hit-test doğruluğu %100 geçer.

### FAZ 3: `velo_paint` (Display List + D3D11/WGPU Compositor) ve `velo_runtime` (`traits.rs` Köprüsü)

* **Görevler:**

  1. `velo_paint`: Display List üretici, Dirty-Rect damage tracking, D3D11/Direct2D/WGPU rasterizer (`border-radius`, `box-shadow`, gradyanlar, `opacity`, `clip-path`, `transform`, `filter`), PNG/JPEG/GIF/WebP/AVIF/SVG dekoderleri ve bellek tavanlı LRU GPU doku önbelleği.

  2. `velo_runtime`: Tek süreçli başlangıç boru hattı (`URL → velo_net → velo_dom → velo_style → velo_layout → velo_paint`) ve `crates/engine/src/traits.rs` implementasyonu (`VeloNativeEngine`).

* **Zorunlu Geçit:** `example.com`, Wikipedia ve lokal görselli/CSS Grid'li test sayfaları piksel-doğru boyanır, kaydırılır, linklere tıklanarak gezilir ve `velo_conformance` piksel-fark (pixel-diff) testinden geçer.

### FAZ 4: `velo_js` Çekirdeği (ECMA-2024+ Bytecode VM + GC + Shapes/IC) ve WebIDL Köprüsü

* **Görevler:**

  1. `velo_js`: NaN-boxed `JsValue`, Lexer/Parser (strict/sloppy/ASI/Annex B), Bytecode Compiler & VM, Hidden Classes (Shapes) + Inline Caching, Generational + Incremental Mark-Sweep-Compact GC.

  2. Dil özellikleri: Closures, Classes + `#private`, ES Modules (`import`/`export`/`import()`), `Promise` + `async`/`await`, Generators, `Proxy`/`Reflect`, `Symbol`, `BigInt`, `Map`/`Set`/`WeakMap`/`WeakSet`, `ArrayBuffer`/`TypedArray`, `RegExp` (u/v/lookbehind), `ICU4X` `Intl`.

  3. WebIDL makro/köprü katmanı + HTML5 Event Loop (Macrotask → Microtask Checkpoint → `rAF`).

* **Zorunlu Geçit:** `velo_conformance` Test262 çekirdek dil alt kümesi, Event Loop görev sırası ve JS ile DOM mutasyonu (`createElement`, `querySelector`, `addEventListener`, `style`) testleri %100 geçer.

### FAZ 5: Web Components (Shadow DOM v1, Custom Elements v1), Gözlemciler ve `contenteditable`

* **Görevler:**

  1. `velo_dom`: `attachShadow` (`open`/`closed`), Declarative Shadow DOM, `<slot>` dağıtımı + `slotchange`, Flat Tree gezintisi, Shadow DOM event retargeting + `composedPath()`.

  2. `velo_dom` + `velo_js`: `customElements.define`/`upgrade`/`whenDefined` ve `[CEReactions]` yaşam döngüsü (`connectedCallback`, `disconnectedCallback`, `attributeChangedCallback`), `ElementInternals`.

  3. `velo_style`: `:host`, `:host()`, `:host-context()`, `::slotted()`, `::part()` ve ShadowRoot `adoptedStyleSheets`.

  4. `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, HTML5 form kontrolleri ve tam `contenteditable="true"` (IME, caret, `beforeinput`/`input`, clipboard, undo/redo).

* **Zorunlu Geçit:** Shadow DOM slot dağıtımı, event retargeting, Custom Elements yaşam döngüsü, `MutationObserver` microtask teslimi ve `contenteditable` Türkçe IME/kopyala-yapıştır testleri %100 geçer.

### FAZ 6: `velo_webapi` Çekirdeği (Fetch+Streams, IndexedDB, WebCrypto, WebSockets, Workers, Service Workers)

* **Görevler:**

  1. `fetch()` + `Streams API` (`ReadableStream`/`WritableStream`/`TransformStream`) + `AbortController` + `XHR` + `History`/`Navigation` SPA API.

  2. `velo_net` + `velo_webapi`: RFC 6455 `WebSocket` (`wss://`, text/binary/fragmentation) ve `EventSource` (SSE).

  3. SQLite WAL tabanlı tam **IndexedDB 3.0** (`IDBDatabase`, `IDBTransaction`, `IDBObjectStore`, `IDBIndex`, `IDBCursor`, `IDBKeyRange`, Structured Clone).

  4. Tam **Web Crypto API** (`crypto.subtle` — AES-GCM/CBC/CTR, RSA, ECDSA/ECDH, Ed25519/X25519, HMAC, SHA, HKDF, PBKDF2).

  5. Dedicated/Shared **Web Workers** (Transferable `ArrayBuffer`/`MessagePort`), **Service Workers** (`register`/`install`/`activate`/`fetch`), `Cache API`, `localStorage`/`sessionStorage`.

* **Zorunlu Geçit:** IndexedDB transaction/index/cursor, WebCrypto E2EE anahtar türetme/şifreleme, WebSocket echo/binary akışı, Worker `postMessage` ve Service Worker `FetchEvent` testleri %100 geçer.

### FAZ 7: `velo_wasm` (WebAssembly 2.0 + SIMD128 + Threads) ve `velo_js` x86_64 Baseline JIT

* **Görevler:**

  1. `velo_wasm`: Wasm 2.0 ikili dekoder + doğrulayıcı + x86_64 JIT/AOT + `VirtualAlloc` guard-page lineer bellek + SIMD128 + Threads/Atomics (`SharedArrayBuffer`) + JS `WebAssembly.*` API'leri.

  2. `velo_js`: Sıcak fonksiyon ve döngüler için x86_64 Windows Baseline JIT derleyicisi + IC entegrasyonu + güvenli deoptimization köprüsü.

* **Zorunlu Geçit:** Wasm 2.0 çekirdek/SIMD test paketi, JS↔Wasm ortak bellek testi ve büyük JS paketlerinde Baseline JIT doğruluk + hızlanma (benchmark) testleri %100 geçer.

### FAZ 8: `velo_media` (`<video>`, Tam MSE, fMP4/WebM Demuxer, Windows DXVA HW Decode, WASAPI, Zero-Copy)

* **Görevler:**

  1. `HTMLMediaElement` durum makinesi, `TimeRanges`, WebVTT `<track>` altyazıları ve tüm medya olayları.

  2. Tam **MSE** (`MediaSource`, `SourceBuffer`, `appendBuffer`/`remove`/`abort`, `segments`/`sequence`, halka tampon frame eviction).

  3. Saf Rust **fMP4 (ISO-BMFF)**, **WebM/Matroska**, Ogg, MP3, WAV, FLAC demuxer'ları.

  4. Windows **MFT + D3D11 DXVA2** donanım video/ses çözücü hattı (H.264, HEVC, VP9, AV1, AAC, Opus + yazılım fallback).

  5. **WASAPI** düşük gecikmeli ses çıkışı + **Audio-Master A/V Senkronizasyon Saati** + `velo_paint` **Zero-Copy `ID3D11Texture2D` Video Katmanı**.

  6. **EME** (`MediaKeys`/`MediaKeySession` + ClearKey CDM + CENC + `CdmAdapter`).

* **Zorunlu Geçit:** Lokal fMP4 ve WebM MSE akışlarında 1080p60/4K video donanım destekli, sesli, ±25 ms A/V senkronlu, seek/pause/kalite değişimi ve sabit RAM tavanıyla kesintisiz oynar.

### FAZ 9: Grafik, Ses ve Gerçek Zamanlı İletişim (`Canvas 2D`, `WebGL 1/2`, `WebGPU`, `WebAudio`, `WebRTC`, `WebAuthn`)

* **Görevler:**

  1. GPU hızlandırmalı `Canvas 2D` ve `OffscreenCanvas` (`toDataURL`, `toBlob`, `getImageData`).

  2. `WebGL 1.0` & `WebGL 2.0` (GLSL ES → HLSL/WGSL çevirici + D3D11/WGPU backend).

  3. `WebGPU` (`navigator.gpu`, WGSL compute/render pipeline).

  4. `Web Audio API` (`AudioContext`, `AudioWorklet`, düğüm grafiği).

  5. `WebRTC` (`RTCPeerConnection`, ICE/STUN/TURN, DTLS-SRTP, `RTCDataChannel`, `getUserMedia`/`getDisplayMedia`).

  6. `WebAuthn` (Windows `webauthn.dll` / Windows Hello köprüsü).

* **Zorunlu Geçit:** Canvas 2D QR/çizim, WebGL2 shader frame testi, WebAudio çıkış testi ve WebRTC loopback DataChannel/MediaStream testleri %100 geçer.

### FAZ 10: `velo_security` & `velo_runtime` — Çok Süreçlilik, Windows Sandbox, Site Isolation ve OAuth/3DS

* **Görevler:**

  1. Süreç ayrımı: Browser Process, Network Process, GPU/Compositor Process ve Site-Isolated Renderer süreçleri.

  2. Windows **AppContainer / Restricted Token + Job Object** sandbox ve Shared-Memory Ring Buffer + Named Pipe IPC.

  3. Browsing Context Groups: `window.open()`, `window.opener`, `postMessage`, cross-origin `iframe`, `COOP`/`COEP`, `bfcache`.

  4. DevTools Protocol temeli ve çöken renderer'ın ana tarayıcıyı etkilemeden tek tıkla yeniden başlatılması.

* **Zorunlu Geçit:** Cross-origin iframe izolasyonu, yapay renderer çökmesinde ana sürecin ayakta kalması, OAuth pop-up + `window.opener.postMessage` akışı ve sandbox yetki kısıtı testleri %100 geçer.

### FAZ 11: Gerçek Dünya Site Doğrulama ve Uyumluluk Sertleştirmesi (`velo_conformance`)

* **Görevler:** Canlı/kayıtlı modern web uygulamalarında uçtan uca uyumluluk hatalarını tespit edip standart düzeyinde düzelt:

  1. **YouTube:** Ana sayfa, arama, kanal, izleme sayfası (Polymer/Shadow DOM/Custom Elements), 1080p60/4K MSE donanım video oynatma, ses, seek, kalite değişimi, yorumlar, koyu tema.

  2. **WhatsApp Web:** QR kod Canvas/DOM çizimi, `wss://` bağlantısı, WebCrypto E2EE el sıkışması, IndexedDB mesaj yükleme, Wasm modülleri, `contenteditable` mesaj yazma/gönderme, medya görüntüleme.

  3. **Discord / GitHub / X / Gmail / Banka OAuth:** SPA yönlendirme, WebSocket/Workers, OAuth pop-up, Canvas/WebGL, dosya yükleme ve form doğrulama.

* **Zorunlu Geçit:** `velo_conformance` canlı doğrulama matrisinde tüm hedef siteler konsol ölümcül hatası olmadan açılır ve temel kullanıcı akışları çalışır.

### FAZ 12: Performans, Bellek Sıkılaştırma ve Velo `v2.0` Varsayılan Motor Entegrasyonu

* **Görevler:**

  1. 2–4 GB RAM / 2 çekirdek profilinde bellek basıncı tepkisi: LRU doku/medya tahliyesi, pasif sekmede zorunlu GC → dondurma → Hard Discard `0 MB` + video saniyesi korumalı lazy restore.

  2. Sıcak yol profilleme (style invalidation, layout, JS IC/JIT, IPC) ve sıfır-kopya optimizasyonları.

  3. Velo'nun `crates/engine/src/traits.rs` üzerinden `velo-web` motorunu varsayılan/seçilebilir motor olarak bağlama.

* **Zorunlu Geçit:** `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` ve `cargo build --release` hatasız geçer; RAM/CPU/FPS telemetri raporu üretilir.

## BÖLÜM 5: OTONOM DEVAM VE ÇIKTI PROTOKOLÜ

1. Çalışmaya hemen **Faz 1**'den başla; her faz tamamlandığında:

   * `ENGINE_STATE.json` (tamamlanan fazlar, aktif faz, geçen/kalan test sayıları, açık `todo!` listesi) ve `ENGINE_ROADMAP.md` dosyalarını güncelle.

   * `cargo test --workspace` çıktısını doğrulayıp kaydet.

2. Tek bir oturum/bağlam sınırı dolduğunda yarım kalan dosyayı mutlaka derlenebilir temiz bir sınırda kapat, `ENGINE_STATE.json` içinde kaldığın tam dosya/fonksiyon/fazı kaydet.

3. Kullanıcı sonraki oturumda yalnızca **`"ENGINE_STATE.json dosyasını oku ve kaldığın fazdan devam et"`** yazdığında hiçbir tamamlanmış adımı tekrar etmeden doğrudan sıradaki geçide doğru kesintisiz ilerle.