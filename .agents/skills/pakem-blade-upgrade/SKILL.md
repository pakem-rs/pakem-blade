---
name: pakem-blade-upgrade
description: >-
  Panduan lengkap optimasi performa loop (O(N^2) context clone) dan penambahan
  fitur parity Laravel Go Blade (PR #312) pada crate pakem-blade sebelum
  diintegrasikan ke laravel-rust / pakem framework.
---

# Pakem Blade — Performance Optimization & Go Blade Parity Upgrade

Skill ini memandu pengembangan `pakem-blade` agar:
1. **Menang atau setara di semua skenario benchmark** melawan Laravel Go Blade (`laravel/go-framework` PR #312).
2. **Memiliki feature parity** dengan Go Blade PR #312 sebelum disandingkan sebagai view engine di `laravel-rust` / `pakem`.

---

## 1. Benchmark Baseline (Intel Core i5-14400F)

| Skenario | Tahap | `pakem-blade` V2 (Baseline) | Go Blade (PR #312) | Target `pakem-blade` |
| :--- | :--- | :---: | :---: | :---: |
| `01_interpolation` | Compile only | **0.92 µs** | 4.35 µs | Pertahankan (< 1 µs) |
| `01_interpolation` | Cold | **2.61 µs** | 23.12 µs | Pertahankan |
| `01_interpolation` | Warm | **2.30 µs** | 3.05 µs | Pertahankan |
| `02_conditionals_nested` | Cold | **4.59 µs** | 41.46 µs | Pertahankan |
| `02_conditionals_nested` | Warm | 3.54 µs | **2.28 µs** | **<= 2.2 µs** |
| `03_loop_50_items` | Cold | 727.31 µs | **142.06 µs** | **<= 100 µs** |
| `03_loop_50_items` | Warm | 705.86 µs | **107.08 µs** | **<= 70 µs** |

Jalankan benchmark untuk verifikasi setiap perubahan:
```powershell
cargo bench --bench blade_bench
```

---

## 2. Fase 1 — Optimasi Kritis Loop & Renderer (`src/renderer.rs`, `src/lib.rs`)

### Akar Masalah Saat Ini
Di `src/renderer.rs` (`render_foreach` & `render_for`):
1. **O(N²) `context.clone()`**: Setiap iterasi memanggil `let mut iter_ctx = context.clone();`, yang mengkloning seluruh `HashMap<String, Value>` (termasuk array `items` yang sedang di-loop!).
2. **Alokasi `json!({...})` untuk `$loop` per iterasi**: Membangun `serde_json::Value::Object` baru di setiap iterasi.
3. **Evaluasi ekspresi berbasis string/regex berulang**: Di dalam body loop, ekspresi seperti `$item.active`, `$loop.iteration`, dan `$item.price | rupiah` di-parse ulang tiap iterasi.

### Langkah Optimasi yang Harus Dilakukan
1. **Ganti `context.clone()` dengan Borrowed Scope Overlay (`RenderScope<'a>`)**:
   - Buat struct `RenderScope<'a>` yang menyimpan `parent: Option<&'a RenderScope<'a>>`, `root: &'a BladeContext`, dan `locals: SmallVec<[(&'a str, Cow<'a, Value>); 4]>` (atau `HashMap<&'a str, &'a Value>` + `LoopMeta`).
   - Lookup variabel mencari di `locals` dari scope terdalam ke `parent`, lalu ke `root.get(...)` — **nol kloning `BladeContext`**.
2. **Struct `LoopMeta` Zero-Allocation untuk `$loop`**:
   - Simpan `LoopMeta { index, iteration, remaining, count, first, last, even, odd, depth, key, parent }` sebagai struct ringan di `RenderScope`, bukan `serde_json::json!({...})`.
   - Resolusi `$loop.iteration`, `$loop.index`, `$loop.first`, `$loop.last`, `$loop.even`, `$loop.odd`, `$loop.remaining`, `$loop.count`, `$loop.depth`, `$loop.parent.*`, `$loop.key`, `$loop.value` langsung dari `LoopMeta` tanpa alokasi heap.
   - Perhatikan juga agar `render_foreach` mendukung **nested loop** (`$loop.parent` menunjuk ke `LoopMeta` luar, dan `depth` bertambah).
3. **Pre-parse / Pre-compile Ekspresi di `CompiledNode` (`src/cache.rs`)**:
   - Pisahkan path lookup sederhana (`$item.name`) dan pipeline filter (`$item.price | rupiah`) saat `compile_source` agar warm render tidak melakukan string splitting / regex di hot path loop.
4. **Pre-allocate Output Buffer**:
   - Gunakan `String::with_capacity(...)` yang proporsional dengan ukuran template saat memulai `render_v2` / `render_cached_v2`.

---

## 3. Fase 2 — Feature Parity dengan Go Blade (PR #312)

Implementasikan fitur-fitur berikut di AST (`src/ast.rs`), Lexer/Parser (`src/lexer.rs`, `src/parser.rs`), Cache (`src/cache.rs`), dan Renderer (`src/renderer.rs`):

### A. Komponen & Slots Lanjutan
- [ ] **`@props(...)` & `@aware(...)`**:
  - Deklarasi props komponen beserta nilai default (e.g. `@props(['type' => 'info', 'message' => null])`).
  - Props otomatis diekstrak dari atribut komponen dan **tidak ikut** masuk ke `$attributes`.
  - `@aware(['color' => 'gray'])` membaca prop dari parent component terdekat jika tidak di-override.
- [ ] **`<x-dynamic-component :component="$name" ... />`**:
  - Merender komponen secara dinamis berdasarkan nilai ekspresi `component`.
- [ ] **Component `Attributes` Bag Lengkap**:
  - Method/helper pada `$attributes`: `merge(...)`, `class(...)`, `only(...)`, `except(...)`, `has(...)`, `hasAny(...)`, `get(...)`, `whereStartsWith(...)`, `whereDoesntStartWith(...)`, `first(...)`, `prepends(...)`.
  - Atribut boolean (`true` hanya menulis nama atribut; `false`/`null` dihilangkan).
- [ ] **Slot Metadata & Attributes**:
  - `$slot->isEmpty()`, `$slot->isNotEmpty()`, `$slot->hasActualContent()`, dan `$header->attributes` pada named slot `<x-slot:header class="...">`.
- [ ] **Package Namespace Components**:
  - Mendukung pemanggilan `<x-billing::invoice />` dan view `billing::components.invoice`.

### B. Layouts, Stacks, & Fragments
- [ ] **`@fragment('name') ... @endfragment`**:
  - Mendukung render parsial hanya untuk fragment tertentu (via API `engine.render_fragment(name, fragment, &ctx)` — penting untuk htmx & `Template::block` di `laravel-rust`).
- [ ] **Stack Directives Lengkap**:
  - `@pushOnce('stack') ... @endPushOnce` / `@pushOnce`
  - `@prependOnce('stack') ... @endPrependOnce`
  - `@pushIf($cond, 'stack') ... @endPushIf`
- [ ] **Include & Section Lanjutan**:
  - `@includeFirst(['custom.nav', 'nav'], $data)`
  - `@each('orders.row', $orders, 'order', 'orders.empty')` (menyediakan `$order`, `$key`, dan `$loop`).
  - `@sectionMissing('name') ... @endif` (melengkapi `@hasSection`).
  - `@parent` di dalam `@section` untuk menyisipkan konten section bawaan layout.

### C. Directives, Escaping, & Extensibility
- [ ] **`@verbatim ... @endverbatim` & `@{{ ... }}`**:
  - Melewati parsing Blade sehingga `{{ ... }}` tetap utuh untuk Vue/Alpine/JS.
- [ ] **`@js($val)`**:
  - Meng-encode nilai menjadi JSON aman untuk konteks atribut/script JS.
- [ ] **`@session('key') ... @endsession`**:
  - Block directive yang merender isi jika key session ada, dengan variabel `$value` tersedia di dalam blok.
- [ ] **`@continue` & `@break` di dalam Loop**:
  - Mendukung `@continue`, `@continue($cond)`, `@break`, `@break($cond)` di dalam `@foreach`, `@forelse`, dan `@for`.
- [ ] **Custom `@if` (`register_if`)**:
  - API untuk mendaftarkan custom conditional directive (misal `disk` -> `@disk('local')`, `@elsedisk('s3')`, `@else`, `@enddisk`, `@unlessdisk('local')`).
- [ ] **Plain-Text Mode (`.blade.txt`)**:
  - Opsi rendering tanpa HTML escaping untuk template email/plain text.
- [ ] **`@inject` & Global Exposed Values**:
  - Dukungan registrasi service/namespace global yang bisa diakses di semua view.

---

## 4. Aturan Verifikasi Sebelum Selesai

1. **All tests pass**: `cargo test` harus lulus 100% termasuk test baru untuk setiap fitur di atas (plus edge case UTF-8, nested loop, nested component `@aware`, dan fragment isolation).
2. **Benchmark target tercapai**: Jalankan `cargo bench --bench blade_bench` dan pastikan `03_loop_50_items/v2_warm_cached` turun dari `705.86 µs` menjadi **<= 107 µs** (setara atau lebih cepat dari Go Blade).
3. **Zero breaking changes**: API publik yang sudah dipakai `pakem` (`BladeEngine::new`, `BladeContext`, `render`, `render_v2`, `render_cached_v2`) tetap kompatibel.
