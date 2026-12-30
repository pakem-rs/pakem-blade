# 📝 Changelog — `pakem-blade`

Semua perubahan penting pada crate **Pakem Blade Engine** (`pakem-blade`) didokumentasikan di dalam berkas ini.

Format pencatatan mengacu pada [Keep a Changelog](https://keepachangelog.com/en/1.0.0/) dan mengikuti standar [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.6.0] - 2026-12-30

### ✨ Transitive Dev Cache Invalidation & Filter `| default` (GitHub Issue `framework#29`)
- **Pelacakan Dependensi Transitif (`src/cache.rs`, `src/renderer.rs`)**:
  - Menambahkan `TemplateCache::get_or_compile_with_deps` dengan BFS + *visited set* agar aman dari circular `@extends`/`@include`. Method lama `get_or_compile` tetap *backward-compatible*.
  - `render_cached_with_options` kini otomatis melacak perubahan pada layout, partial, dan komponen turunan di `CacheMode::Development`.
- **Filter `| default` Quote-Aware (`src/lib.rs`)**:
  - Mengganti `split('|')` naif dengan `split_filter_pipes` yang *quote-aware* (mengabaikan `|` di dalam `"..."`/`'...'` serta operator logika `||`) dan memakai `BladeContext::split_arguments` untuk argumen filter.
  - Menambahkan filter `default` yang mengganti variabel hilang, `null`, atau `""`, mempertahankan `false` dan `0`, mendukung chaining, serta tetap melewati HTML escaping.
- **Pengujian (`tests/issue29_tracks_a_e_test.rs`)**: Menambahkan uji regresi untuk invalidasi transitif dan filter `default`.

---

## [1.5.0] - 2026-12-22

### ✨ Penyelarasan Five Cores v2 — `meta` Registry (Step 3A) & `DiscoveredComponent` (Step 4)
- **Modul `meta` & Feature `manifest` (`src/meta.rs`, `Cargo.toml`)**:
  - Menambahkan feature opt-in `manifest = ["dep:inventory"]` (default off) dan modul `pakem_blade::meta` berisi `InputMeta`, `SlotKind`, `SlotMeta`, `ManifestEntry`, `inventory::collect!(ManifestEntry)`, serta macro `register_component_slot!` agar `pakem-blade`, `pakem-derive`, dan `pakem` berbagi satu registry asiklik.
- **Ekstraksi Komponen Statis (`src/analyzer.rs`)**:
  - Menambahkan `DiscoveredComponent` dan `AnalysisResult::components` untuk mengekstrak komponen di bawah `components/` beserta prop wajib (`@props`) dan slot-nya (`$slot`, `$slot_<name>`, `$slots.<name>`) secara deterministik.

---

## [1.4.0] - 2026-12-21

### ✨ Five Cores — `Diagnostic`, 3-Color DFS `Analyzer`, & Zero-Copy Arena AST Component Slots
- **Diagnostik Terstruktur (`src/diagnostic.rs`)**:
  - Menambahkan modul `std`-only `diagnostic` dengan `Severity`, `InputType`, `FileId`, `SourceTable` (path deduplication), `ByteSpan`, `SourceSpan`, `line_col_utf8`, `Diagnostic`, dan `DiagnosticBag`.
- **Static Analyzer 3-Color DFS & Path Guard (`src/analyzer.rs`)**:
  - Menambahkan `SafeIncludeRoot` (`resolve`, `resolve_with_extensions`), deteksi siklus berbasis 3-color DFS (`BLADE-E006`) yang tetap meloloskan diamond include, validasi duplikasi `@section` (`BLADE-W001`), batas kedalaman (`BLADE-E005`), batas ukuran (`BLADE-E004`), dan proteksi path traversal/symlink (`BLADE-E003`).
  - Mendukung ekstensi `.blade` di `SafeIncludeRoot` dan `BladeEngine::collect_templates` selain `.blade.rs`, `.blade.php`, dan `.html`.
- **Zero-Copy Arena AST & Blade Component Slots (`src/arena.rs`)**:
  - Menambahkan `ArenaTemplate` datar dengan `NodeId`, `AttrSpan`, parser single-pass `parse_arena` tanpa regex, serta `render_arena_into` (lazy slot slice, scope komponen terisolasi, single `&mut String` buffer, batas `SafeHtml`, dan validasi `@props` / `<x-slot:...>` pada analyzer: `BLADE-E010`..`BLADE-E012`, `BLADE-E020`..`BLADE-E023`).

---

## [1.3.1] - 2026-12-20

### 🐛 Perbaikan Issue #27 & #26 Support
- **Feature `sanitize` Aktif Bawaan (`Cargo.toml`)**:
  - Memasukkan `"sanitize"` ke `default` features agar `SafeHtml::clean(...)` langsung menyaring & merender tag HTML aman (`<p>`, `<strong>`, `<a href="...">` dengan `rel="noopener noreferrer"`) tanpa konfigurasi tambahan.
- **`htmlspecialchars_decode` & `BladeContext::contains_key` (`src/safe_html.rs`, `src/lib.rs`, `src/renderer.rs`)**:
  - Menambahkan fungsi dan pipe filter `htmlspecialchars_decode` yang didekode lalu disanitasi via `SafeHtml::clean` saat digunakan di `{!! ... !!}`.
  - Menambahkan `BladeContext::contains_key` untuk mendukung *insert-if-absent* di `pakem` (`BoundViewBuilder` / `render_with_session`).

---

## [1.3.0] - 2026-12-19

### 🛡️ Phase 10b — `SafeHtml`, `IntoSafeHtml` & Batas Anti-XSS `{!! expr !!}`
- **`SafeHtml` & Feature `sanitize` (`src/safe_html.rs`, `Cargo.toml`)**:
  - Menambahkan `SafeHtml` dengan field dalam privat, `SafeHtml::clean` berbasis `ammonia` (allowlist tag/atribut aman, menghapus `<script>`/`<iframe>`/`<object>`/`on*`/`javascript:`/`data:`, memaksa `rel="noopener noreferrer"`), dan escape hatch eksplisit `SafeHtml::trust_raw_unchecked`.
  - Menambahkan trait `IntoSafeHtml` (hanya untuk `SafeHtml` & `&SafeHtml`) serta `BladeContext::insert_raw` sehingga string biasa ditolak pada waktu kompilasi.
- **Penegakan Render `{!! expr !!}` (`src/renderer.rs`)**:
  - Hanya nilai bertipe `SafeHtml` yang dirender mentah; `String`/`&str` biasa otomatis di-escape dengan `push_html_escaped`.

---

## [1.2.0] - 2026-12-04

### ✨ Template Fragments, Modular Features & Expression Helpers
- **Direktif `@fragment('name') ... @endfragment` (`src/ast.rs`, `src/parser.rs`, `src/cache.rs`, `src/renderer.rs`)**:
  - Mendukung blok fragment terstruktur pada AST, parser, cache V2 (`CompiledNode::Fragment`), dan renderer untuk merender potongan template secara terpisah (ideal untuk HTMX / partial updates).
- **Modular Cargo Feature Flags (`Cargo.toml`)**:
  - Menambahkan fitur modular `default = ["indonesian-script", "wasm", "production-shield"]` dengan dependensi `indonesian-script` bersifat opsional (`dep:indonesian-script`) sehingga pengguna dapat memperkecil dependency tree bila tidak membutuhkan fitur tertentu.
- **Ekspresi & Custom Function Helpers (`src/lib.rs`, `src/renderer.rs`)**:
  - Menambahkan `register_function` dan `eval_val` serta penyempurnaan evaluator ekspresi dan renderer V2 (44/44 unit test lulus).

---

## [1.1.4] - 2026-12-04

### ⚡ Optimasi Loop Renderer V2 (5x Lebih Cepat)
- Menghilangkan `context.clone()` berulang di setiap iterasi pada `render_foreach` (`Array` dan `Object`) serta `render_for` di `src/renderer.rs`, mengubah kompleksitas cloning konteks dari $O(N^2)$ menjadi $O(N)$ (`1x` clone per loop).
- Hasil benchmark Criterion `03_loop_50_items`:
  - `v2_warm_cached`: turun dari `1,071.1 µs` menjadi **`213.18 µs`** (`-80.15%`, **~5.0x lebih cepat**).
  - `v2_cold_compile_render`: turun dari `1,071.4 µs` menjadi **`211.77 µs`** (`-80.47%`, **~5.1x lebih cepat**).
  - Seluruh 44 unit test lulus tanpa regresi.

---

## [1.1.3] - 2026-12-03

### 🧹 Pembersihan Engine Legacy & Zero Compiler Warnings
- Menghapus sisa kode engine regex legacy yang sudah tidak terpakai setelah migrasi penuh ke pipeline V2 AST (54 `LazyLock<Regex>` statics dan metode pemrosesan lama).
- Menghilangkan seluruh **56 compiler `dead_code` warnings** sehingga kompilasi lebih cepat dan binary lebih ramping.

---

## [1.1.2] - 2026-12-03

### 🐛 Perbaikan Keamanan UTF-8 & Dokumentasi
- Memperbaiki potensi *panic* pada evaluator operator ternary `?` (`src/lib.rs`) saat karakter sebelum `?` merupakan karakter UTF-8 multi-byte (seperti emoji), dengan pengecekan byte ASCII aman (`expr.as_bytes()[q_idx - 1] != b'?'`).
- Menambahkan unit test `test_blade_utf8_emoji_in_ternary_and_expressions`.
- Menyelaraskan `README.md` dengan filosofi PAKEM (*Productivity · Performance · Safety · Simplicity*).

## [1.1.1] - 2026-12-02

### 🔄 Pengalihan Jalur Default ke Compiler V2
- Mengalihkan implementasi internal `BladeEngine::render()` dan `BladeEngine::render_string()` untuk langsung memakai pipeline Pakem Blade V2 (`Lexer -> Parser -> AST -> Renderer`).
- Menyesuaikan evaluasi `@auth`/`@guest` (`context.eval_truthy`) dan pemformatan angka bulat `Value::Number` pada `@eval_is` agar 100% paritas dengan perilaku V1 (43/43 unit test lulus).

## [1.1.0] - 2026-12-02

### ⚡ Pakem Blade Compiler V2 (Lexer, Parser, AST, Cache & Renderer)
- Menambahkan arsitektur compiler V2 terstruktur (`lexer`, `ast`, `parser`, `renderer`, `cache`) secara paralel di samping engine regex lama:
  - `lexer::tokenize`: single-pass zero-copy scanner dengan `Span` (`line:col` UTF-8), balanced delimiters, dan proteksi email/CSS `@at-rule`.
  - `parser::parse`: parser AST deterministik tanpa `panic!` dengan diagnostik `BladeError` terstruktur.
  - `cache::TemplateCache`: cache terkompilasi berversi (`CACHE_FORMAT_VERSION = 1`), FNV-1a `source_hash`, mode `Development` & `Production`, serta pelacakan dependensi otomatis.
  - `renderer`: `BladeEngine::render_v2()`, `render_string_v2()`, `render_cached_v2()`, *fast-path* HTML escaping, dan validasi anti *path-traversal* (`InvalidTemplatePath`).
- **Benchmark Criterion (`benches/blade_bench.rs`)** — `v2_warm_cached` vs `v1_regex`:
  - `01_interpolation`: **3.36 µs** vs 17.37 µs (**5.17× lebih cepat**)
  - `02_conditionals_nested`: **4.28 µs** vs 58.91 µs (**13.76× lebih cepat**)
  - `03_loop_50_items`: **1.12 ms** vs 2.23 ms (**2.00× lebih cepat**)
  - `04_layout_component_include`: **11.97 µs** vs 99.62 µs (**8.32× lebih cepat**)

## [1.0.5] - 2026-11-27

### 🚀 Standalone Crate Extraction & Crates.io Release
- **Modularisasi Mesin Template**:
  - Diterbitkan sebagai crate mandiri berkecepatan tinggi di [crates.io/crates/pakem-blade](https://crates.io/crates/pakem-blade).
  - Mengadopsi arsitektur terisolasi dengan dependensi minimal: `regex`, `serde`, `serde_json`, `chrono`, dan `indonesian-script`.
- **Ekosistem Fitur Lengkap**:
  - **Layout Inheritance**: `@extends`, `@section`, `@yield`, `@hasSection`.
  - **Modern Blade Components**: Self-closing `<x-alert ... />`, block component `<x-card>...</x-card>`, dan named slots (`<x-slot:header>...</x-slot:header>`).
  - **Parameter Sub-View `@include`**: Mendukung array binding `['key' => $val]` dan `compact(...)` dengan isolasi sub-context.
  - **Asset Bundler Integration**: Direktif `@vite(['...'])` dan Laravel Mix helper `mix('...')`.
  - **Production Template Shield**: Direktif `@productionShield` (Anti-Inspect element, pemblokir pintasan DevTools/View Source, anti-debugger interval loop, deteksi resizing jendela browser, dan proteksi CSS `user-select: none`).
  - **HTML Minification**: Helper `.minify()` dan pemangkas whitespace/komentar HTML otomatis.
  - **Pipeline Filter Berantai**: Filter native Rust (`rupiah`, `slug`, `uppercase`, `limit`, dll.) dengan dukungan fallback filter kustom.
  - **BladePluginRunner Interface**: Abstraksi trait `BladePluginRunner` untuk eksekusi WebAssembly Sandbox (`@wasm`) dan Indonesian Script (`@eval_is`).
