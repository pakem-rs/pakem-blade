# 🔌 Framework Adapters (`pakem-blade`)

`pakem-blade` sengaja dirancang sebagai crate **standalone** tanpa dependensi web framework (`axum`, `actix-web`, dll.) agar cepat dikompilasi dan bebas *vendor lock-in*.  
Anda dapat menghubungkannya ke framework Rust mana pun hanya dengan adapter tipis berikut.

---

## 1. Axum 0.8

```rust
use axum::{
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
    Router,
};
use pakem_blade::{
    cache::{CacheMode, TemplateCache},
    renderer::render_cached_v2,
    BladeContext, BladeEngine,
};
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    blade: Arc<BladeEngine>,
    cache: Arc<TemplateCache>,
}

fn render_blade(state: &AppState, view: &str, ctx: &BladeContext) -> Response {
    match render_cached_v2(&state.blade, view, &state.cache, ctx) {
        Ok(html) => Html(html).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

async fn index(State(state): State<AppState>) -> Response {
    let mut ctx = BladeContext::new();
    ctx.insert("title", "Halo Axum + Pakem Blade");
    render_blade(&state, "welcome", &ctx)
}

#[tokio::main]
async fn main() {
    let mut blade = BladeEngine::new();
    blade.register_template("welcome", "<h1>{{ title }}</h1>");

    let state = AppState {
        blade: Arc::new(blade),
        cache: Arc::new(TemplateCache::new(CacheMode::Production)),
    };

    let app = Router::new().route("/", get(index)).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
```

---

## 2. Actix-web 4

```rust
use actix_web::{get, web, App, HttpResponse, HttpServer, Responder};
use pakem_blade::{
    cache::{CacheMode, TemplateCache},
    renderer::render_cached_v2,
    BladeContext, BladeEngine,
};
use std::sync::Arc;

struct AppState {
    blade: BladeEngine,
    cache: TemplateCache,
}

#[get("/")]
async fn index(data: web::Data<Arc<AppState>>) -> impl Responder {
    let mut ctx = BladeContext::new();
    ctx.insert("title", "Halo Actix-web + Pakem Blade");

    match render_cached_v2(&data.blade, "welcome", &data.cache, &ctx) {
        Ok(html) => HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(html),
        Err(err) => HttpResponse::InternalServerError().body(err.to_string()),
    }
}
```

---

## 3. Laravel Rust (`laravel/rust-framework`)

Jika Anda menggunakan `laravel/rust-framework` dan ingin memakai sintaks Blade (`.blade.html`, `.blade.txt`, `@extends`, `@section`, `@fragment`, `<x-...>` components), Anda dapat memasang `pakem-blade` sebagai ekstensi pihak ketiga melalui trait `Engine` milik framework tersebut:

1. Tambahkan di `Cargo.toml` aplikasi Anda:

```toml
[dependencies]
pakem-blade = { version = "1.2", default-features = false }
```

2. Buat adapter `BladeAdapter` yang mengimplementasikan trait `Engine` dari `laravel/rust-framework`:
   - Gunakan `TemplateCache::new(CacheMode::Development)` saat `APP_DEBUG=true` dan `CacheMode::Production` di production.
   - Konversi map/JSON data view menjadi `BladeContext` (`ctx.insert(key, value)`).
   - Gunakan `render_cached_v2(&engine, template_name, &cache, &ctx)` (atau `render_source_v2` untuk template dinamis) untuk merender HTML dengan auto-escaping aktif secara default.
   - Untuk partial/HTMX fragment (`View::fragment("list")`), render blok `@fragment('list') ... @endfragment`.
3. Daftarkan adapter tersebut untuk ekstensi `.blade.html` dan `.blade.txt` di `ViewServiceProvider` aplikasi Anda.

---

## 4. Pakem Framework (`pakem`)

Pada **Pakem Framework**, `pakem-blade` sudah terintegrasi secara native melalui `View::make(...)` di `pakem::prelude::*`:

```rust
use pakem::prelude::*;

pub async fn index(req: Request) -> impl IntoResponse {
    View::make("dashboard.index")
        .with("title", "Dashboard — Pakem")
        .render(req)
        .await
}
```
