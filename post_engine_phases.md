# VELO BROWSER (v2.0.0) — FAZ 13–17 UYGULAMA REHBERİ

## (Native Win32/Direct2D Kabuk · Chrome/Zen UX & Eklentiler · Otomatik Güncelleyici · Resimli Benchmark Motoru · GitHub Lansmanı)

Bu dosya, `continuation_phases.md` içindeki **Faz 12** tamamlanıp `velo-web` motoru `crates/engine/src/traits.rs` üzerinden entegre edildikten sonra Velo'yu son kullanıcıya hazır, amiral gemisi **v2.0.0** ürününe dönüştürecek aşamaları içerir. Her fazı başlatırken kodlama ajanına şu komutu ve ilgili faz bloğunu ver:

> `ENGINE_STATE.json` dosyasını oku, önceki fazların `cargo test --workspace` ile geçtiğini doğrula ve aşağıdaki **FAZ X** şartnamesini eksiksiz uygula.

## FAZ 13: NATIVE WIN32 + DIRECT2D / DIRECTWRITE KABUK (`crates/ui` — `iced` SÖKÜMÜ)

### 13.1 Bağımlılık Temizliği ve Modüler Mimari

* `Cargo.toml` ve `crates/ui/Cargo.toml` içinden `iced`, `wgpu` ve `winit` bağımlılıklarını tamamen kaldır (`cargo tree -p velo-ui` ile sıfır kalıntı doğrulanacak).

* `windows` crate'ine yalnızca gerekli Win32, Direct2D, DirectWrite, DXGI, DWM ve IMM32 feature'larını ekle.

* `crates/ui/src/` dizinini temiz modüllere böl:

  * `main.rs`: `PerMonitorV2` DPI bilinci, single-instance (`Named Mutex` + `WM_COPYDATA`), panic hook + rotasyonlu log (`%LOCALAPPDATA%\Velo\logs\`, maks 3 dosya), `GetMessageW` ana mesaj döngüsü (**boşta %0.0 CPU, 0 sürekli timer**).

  * `gfx/`: `context.rs` (`ID2D1Factory1`, `ID2D1HwndRenderTarget`, `WM_DPICHANGED`, `D2DERR_RECREATE_TARGET` otomatik kurtarma), `text.rs` (önbellekli `IDWriteTextFormat`/`IDWriteTextLayout`, ClearType, ellipsis, piksel ölçümü), `icons.rs` (statik `ID2D1PathGeometry`), `theme.rs` (Açık, Koyu, Chrome Incognito Slate, 4px/8px ölçek, 1px hairline).

  * `layout.rs` & `widgets.rs`: Deterministik yerleşim primitifleri (`setting_row`, `segmented_control`, `button`, `toggle`, `scroll_area`). `Performance Profile` (`Auto`, `Eco (Low-Spec)`, `Standard`) dahil tüm ayar satırları 800px / 1024px / 1440px genişliklerde sıkışmadan/taşmadan çizilir.

  * `input.rs`: Native DirectWrite metin kutusu (`WM_CHAR`, `WM_KEYDOWN`, Windows IME `WM_IME_COMPOSITION`, fare/klavye seçimi, Win32 pano; caret `SetTimer` yalnızca odak varken çalışır).

  * `window.rs`: Frameless `WndProc`, `WM_NCCALCSIZE`, `WM_GETMINMAXINFO` (maximize taşma düzeltmesi), Windows 11 Snap Layouts (`HTMAXBUTTON`), çoklu monitör work-area koruması, `WM_SIZE`/`WM_MOVING` sırasında throttled bounds güncellemesi.

  * `pages/`: **0-Motor (Saf Direct2D) Dahili Sayfalar:** `newtab.rs` (normal + Gizli Yeni Sekme), `settings.rs`, `history.rs`, `downloads.rs`, `bookmarks.rs`, `extensions.rs`, `about.rs`.

### 13.2 Owned Win32 `WS_POPUP` Z-Order Overlay Mimarisi (`crates/ui/src/overlays/`)

* `popup_host.rs`: `CreateWindowExW` (`hWndParent = main_hwnd`, `WS_POPUP | WS_CLIPSIBLINGS`, `DWMWCP_ROUND`) ile doğal olarak motor yüzeyinin üstünde çizilen Direct2D popover'lar:

  * Command Palette & Tab Search (`Ctrl+K` / `Ctrl+Shift+A`), Ana Menü, Sekme Sağ Tık Menüsü, Site Shield Popover, İndirme Popover, Incognito Oturum Popover, Eklentiler Menüsü, Sayfa İçi Arama (`Ctrl+F`) ve Event-Driven Compact Mode (`Alt+C`, `TrackMouseEvent`, 0 polling).

* `webview_popup.rs`: Eklenti popup'ları ve Zen Glance (`Alt + Sol Tık`) için havuzlu owned popup host (kapanınca 0 RAM).

### 13.3 Faz 13 Zorunlu Geçit

* `cargo tree -p velo-ui` çıktısında `iced`, `wgpu` ve `winit` sıfırdır.

* `setting_row` / `segmented_control` 800px–1440px taşma sıfır testleri ve `input.rs` birim testleri %100 geçer.

* Boşta yeni sekme (`velo://newtab`) açılışında CPU `< %0.2` ve RAM `< 35 MB` olarak doğrulanır.

## FAZ 14: CHROME + ZEN HİBRİT UX, GİZLİ MOD, KIRIK ÖZELLİK ONARIMI VE EKLENTİLER

### 14.1 Çift Yerleşim & Üretkenlik Akışları

* **Classic Top (Chrome)** ve **Zen Sidebar** (sürüklenebilir/kaydedilebilir genişlik) arasında tek tıkla geçiş; her iki düzende 2px yükleme çizgisi, tıklanabilir ses/mute ikonu ve uyuyan sekme kesik halkası.

* **Lazy Workspaces (`Alt+1..8`)**, **Lazy Essentials** (açılışta motor üretmeden ilk tıkta lazy init), **Collapsible Tab Groups** ve **Split View (`Ctrl+Alt+S`/`H`/`V`)** (1.5px yüksek kontrastlı aktif panel odak kenarlığı).

* Tam klavye kısayolları: `Ctrl+T`, `Ctrl+W`, `Ctrl+Shift+T` (son 20+ sekme/grup yığını), `Ctrl+Tab`, `Ctrl+1..9`, `Ctrl+L`/`Alt+D`, `Ctrl+R`/`F5`, `Ctrl+F`, `Ctrl+D`, `Ctrl+Shift+B`, `Ctrl+Shift+N`, `Ctrl+Shift+E`, `Alt+C`, `Ctrl+K`, `Ctrl++`/`-`/`0`, `F11`, `Alt+Left`/`Right`.

### 14.2 Chrome Seviyesi Gizli Mod (Incognito) & Layout Koruması

* İzole bellek içi gizli oturum (sıfır geçmiş, sıfır oturum, sıfır kalıcı çerez yazımı).

* **Layout Koruması:** `Classic Top (Chrome)` düzeninde gizli pencere/sekme açıldığında düzen asla `Zen Sidebar`'a sıfırlanmaz.

* Belirgin koyu slate Incognito paleti (`#1B1C20` çerçeve, `#2B2D35` aktif sekme & omnibox, `#6E7BF2` vurgu), pencere başlığında `— Gizli`, kalıcı Incognito ikonu + `"Gizli"` rozeti (tek tıkla oturumu kapat popover'ı) ve özel Direct2D Gizli Yeni Sekme.

### 14.3 Bookmarks, Adblock, Chrome Import ve Chrome Eklentileri

* **Bookmarks:** SQLite CRUD + kalıcılık, adres çubuğu yıldızı + `Ctrl+D`, `Ctrl+Shift+B` yer imi çubuğu ve `velo://bookmarks`.

* **Lock-Free Ağ + Kozmetik Adblock:** Tüm sekmelerde gömülü temel reklam/izleyici kural tabanı + kozmetik CSS gizleme + `velo://`/whitelist lock-free bypass + Site Shield popover'ı.

* **Import from Chrome:** `Local State` profil tespiti, Chrome açıkken kilitli `History` SQLite dosyasını geçici kopyadan okuma, `Bookmarks` JSON + `History` (WebKit epoch dönüşümü) arka plan aktarımı ve anında UI yenileme.

* **Chrome Eklentileri (`velo://extensions`):** CRX3/CRX2 (zip-slip korumalı) + Unpacked + Chrome Web Store URL/ID indirme, `_locales` `__MSG_` çözümleme, toolbar sabit ikonlar + havuzlu `WS_POPUP` popup host ve `allow_in_incognito` filtresi.

### 14.4 Faz 14 Zorunlu Geçit

* Gizli mod layout koruması, Bookmarks CRUD, Adblock engelleme/bypass, Chrome Import (temp-copy History) ve CRX3/zip-slip/manifest testleri `cargo test --workspace` ile %100 geçer.

## FAZ 15: ZERO-LEAK PROFİL İZOLASYONU, DAYANIKLILIK VE OTOMATİK GÜNCELLEYİCİ

### 15.1 Temiz İlk Açılış & Dayanıklılık

* Debug (`%LOCALAPPDATA%\Velo-Dev\`) vs Release (`%LOCALAPPDATA%\Velo\`) izolasyonu; `--portable` (veya `portable.flag`), `--fresh`, `--reset-profile` bayrakları.

* Varsayılan temiz `NewTab` başlangıcı; bozuk session dosyasında çökmeden temiz kurtarma; `velo://settings` altında **"Tarama Verilerini Temizle"** ve **"Tarayıcıyı Sıfırla"**.

* Çöken renderer sürecinde yalnızca o sekmede sade kurtarma ekranı; ana pencere asla çökmez.

### 15.2 Manuel Taratma Gerektirmeyen Otomatik Güncelleyici (`updater.rs`)

* Açılışta \~4 sn sonra ve her 4 saatte bir `ETag`/`If-None-Match` (`304 Not Modified`) ile sessiz GitHub Releases API kontrolü; SemVer kıyaslaması; çevrimdışı/404 durumunda sessiz geçiş.

* Yeni sürümde WebView/motor yüzeyinin üstünde otomatik beliren tek satırlık bildirim şeridi: `Velo vX.Y.Z hazır` · **\[Güncelle\]** · **\[Notlar\]** · **\[Kapat\]**.

* Arka planda `*-setup.exe` + `SHA256SUMS.txt` indirme, **zorunlu SHA-256 doğrulama** ve Inno Setup `/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS` başlatma.

### 15.3 Faz 15 Zorunlu Geçit

* Debug/Release profil izolasyonu, bozuk session kurtarma ve güncelleyici (`SemVer`, `ETag`/`304`, SHA-256 doğrulama) testleri %100 geçer.

## FAZ 16: TEKNİK BENCHMARK MOTORU VE RESİMLİ GRAFİK ÜRETİCİ (`tools/velo-bench` + `scripts/benchmark.ps1`)

### 16.1 Yerel Rust Ölçüm Motoru (`tools/velo-bench`)

* **%100 İzole Çift Katmanlı Süreç Ataması:** Temiz geçici profil (`--user-data-dir=<tmp>` / `-profile <tmp> -no-remote`) + Windows **Job Object** + `CreateToolhelp32Snapshot` PID/PPID/komut-satırı eşleşmesi. Koşu öncesi 3 sn sistem CPU gürültüsü kontrolü (`> %8` → `noisy_host: true`).

* **Gömülü Deterministik Lokal Fixture & Beacon Sunucusu (`127.0.0.1:<ephemeral_port>`):**

  * `/coldstart` (`CreateProcessW` `QueryPerformanceCounter` → `requestAnimationFrame` `/beacon?stage=dom|first_paint|load`),

  * `/fixtures/spa-heavy` (5.000+ DOM, Grid/Flexbox, scroll/mutasyon + JS/Wasm),

  * `/fixtures/ad-heavy` (40+ reklam/izleyici kalıbı + kozmetik kutular),

  * `/fixtures/canvas-media` (GPU/VRAM ve tek-GPU ayrımı testi),

  * Opsiyonel `--include-live-web` (ayrı kategori).

* **250 ms Düşük Seviye Windows Sayaçları (Tüm Süreç Ağacı Toplamı):** `PrivateWorkingSetSize`, `PrivateUsage` (Commit MB), `WorkingSetSize`/`PeakWorkingSetSize`, Windows PDH GPU (`Dedicated VRAM` + `Shared GPU Memory`), `GetProcessTimes` (`CPU %`, boşta `CPU ms/dk`), `PageFaultCount/sn`, `GetProcessIoCounters` (IOPS/MB), Süreç/Thread/Handle/GDI-USER.

### 16.2 8 Aşamalı Senaryolar & Saf Rust Çift-Temalı SVG + `@2x` PNG Grafikler

* **Senaryolar (1 Warmup + Varsayılan `N = 5` Koşu; `p50`, `p95`, `min`/`max`, `σ`, `IQR`, `Δ% vs Velo`):**

  * **S1:** Cold Start (`HWND` + `first_paint` + `load` ms)

  * **S2:** Idle Baseline (60 sn)

  * **S3:** 5 Sekme Ağır Deterministik Yük

  * **S4:** 15 Sekme Çoklu Yük + 240 sn Zaman Serisi Bellek Eğrisi (`benchmarks/raw/<browser>_s4_timeseries.csv`)

  * **S5:** Adblock Ağ & Render Verimliliği

  * **S6:** Hard Discard Geri Yükleme & Sekme Aktivasyon Gecikmesi

  * **S7:** 2-Çekirdek Kısıtlı Donanım Simülasyonu (`SetProcessAffinityMask(..., 0x03)`)

  * **S8:** Disk Ayak İzi (Installer + Kurulu MB) & Kapalıyken Arka Plan Servis/Görev Denetimi (`Velo: 0`)

* **6 Adet Vercel/Geist Grafik (`resvg` + `tiny-skia` + `fontdb` — yalnızca `velo-bench` içinde; her biri `dark`/`light` × `.svg`/`.png` `@2x`):**

  1. `hero-scorecard-{dark,light}.{svg,png}`

  2. `memory-lifecycle-{dark,light}.{svg,png}`

  3. `s4-memory-timeline-{dark,light}.{svg,png}`

  4. `cold-start-and-gpu-{dark,light}.{svg,png}`

  5. `low-spec-2core-{dark,light}.{svg,png}`

  6. `adblock-and-footprint-{dark,light}.{svg,png}`

* **Sıfır Uydurma Kuralı:** Test makinesinde kurulu olmayan tarayıcılar asla `0` barı çizilmeden `Not installed on test host` olarak gösterilir.

* `--sync-readme` bayrağı `README.md` içindeki `<!-- BENCHMARK:START -->` ... `<!-- BENCHMARK:END -->` bloğunu `host_fingerprint`, GitHub Dark/Light `<picture>` `.png` resimleri, `.svg` linkleri ve S1–S8 istatistik tablolarıyla otomatik günceller.

### 16.3 Faz 16 Zorunlu Geçit

* `cargo test -p velo-bench` (istatistik, süreç ağacı, lokal fixture/beacon sunucusu, geçerli PNG header + boyut kontrolü, `--sync-readme`) %100 geçer.

* `scripts/benchmark.ps1 -Runs 3` çalıştırılıp gerçek ölçüm dosyaları (`benchmarks/results.json`, `benchmarks/RESULTS.md`, `benchmarks/METHODOLOGY.md`, `benchmarks/raw/*.csv`, `benchmarks/charts/*-{dark,light}.{svg,png}`) üretilir.

## FAZ 17: AMİRAL GEMİSİ `README.md`, `CHANGELOG.md`, INSTALLER VE GITHUB RELEASE (`v2.0.0`)

### 17.1 Amiral Gemisi `README.md` (İngilizce Global Lansman)

* **Hero & İndirme CTA:** Native Rust + Win32/Direct2D + `velo-web` değer önermesi, rozetler (Latest Release, CI, Windows x64, Rust, License) ve doğrudan indirme linkleri (**Installer**, **Portable `.exe`**, **Changelog**, **Benchmarks**, **Engine Roadmap**).

* **Why Velo Beats Chrome, Brave, and Zen:** Somut, dürüst karşılaştırma + özellik matrisi tablosu.

* **Engineering Architecture:** Native Win32/Direct2D + `GetMessageW` 0.0% Idle CPU, Owned `WS_POPUP` Z-Order, `velo-web` 12-crate motor mimarisi, 2–4 GB RAM bellek disiplini ve Lock-Free Adblock.

* **Visual Technical Benchmarks:** `<!-- BENCHMARK:START -->` ... `<!-- BENCHMARK:END -->` otomatik senkronize `<picture>` `.png` grafikler + tablolar + tek komut tekrarlama bloğu (`pwsh -File scripts/benchmark.ps1 -Runs 5 [-SimulateLowSpec] [-IncludeLiveWeb]`).

* **Chrome Extensions, Zero-Effort Auto-Updates, Keyboard Shortcuts, Build from Source & Privacy Guarantee.**

### 17.2 Release, Installer (`velo.iss`) ve CI/CD

* `Cargo.toml` release profili (`opt-level = 3`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`), `main.rs` GUI subsystem, `build.rs` `assets/velo.ico` + sürüm metadatası.

* `installer/velo.iss`: Sabit `AppId`, `CloseApplications=yes`, `http`/`https`/`.html` + `RegisteredApplications` kaydı, sıfır yerel profil artığı.

* `.github/workflows/ci.yml`: Tüm workspace (`crates/velo_web/*`, `tools/velo-bench` dahil) için `fmt`, `clippy --all-targets -- -D warnings`, `test`, `build --release`.

* `.github/workflows/release.yml`: `v*` tag push ile portable `.exe` + Inno Setup `*-setup.exe` + `SHA256SUMS.txt` + `CHANGELOG.md` sürüm notlarıyla GitHub Releases **Latest** yayını.

* `CHANGELOG.md` içine `v2.0.0` kaydını ekle; `scripts/release.ps1` akışını doğrula (kendiliğinden `git push` yapma).

### 17.3 Final Lansman Kapısı

* `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` ve `cargo build --release` hatasız geçer.

* Temiz `%LOCALAPPDATA%\Velo` diziniyle release `.exe` tek temiz Direct2D `velo://newtab` ile açılır.

* Son raporda `v2.0.0` sürümünü GitHub'a yayınlamak için çalıştırılacak tek `scripts/release.ps1` komutu sunulur.