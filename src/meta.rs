//! Zero-Alloc SlotMeta & Inventory Registry (Step 3A — Host Crate `pakem-blade`)
//!
//! Seluruh tipe di sini bersifat `'static`, `Copy`, dan bebas alokasi heap agar
//! `pakem-blade`, `pakem-derive`, `pakem`, dan `pakem::flow` dapat berbagi satu
//! registry `inventory` tanpa siklus dependensi.

pub use crate::diagnostic::InputType;
#[doc(hidden)]
pub use inventory as __inventory;
use serde::Serialize;

/// Deskriptor statis untuk satu input/field pada Request, Component, atau Action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputMeta {
    pub name: &'static str,
    pub ty: InputType,
    pub required: bool,
    pub rules: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// Kategori slot pada ekosistem Pakem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Component,
    Action,
    ViewComposer,
}

impl SlotKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Action => "action",
            Self::ViewComposer => "view_composer",
        }
    }
}

/// Deskriptor statis tanpa alokasi untuk Component, Action, maupun ViewComposer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotMeta {
    pub id: &'static str,
    pub kind: SlotKind,
    pub description: &'static str,
    pub example: &'static str,
    pub inputs: &'static [InputMeta],
}

/// Entri statis yang dikumpulkan melalui `inventory::collect!`.
#[derive(Debug, Clone, Copy)]
pub enum ManifestEntry {
    Route {
        method: &'static str,
        path: &'static str,
        name: &'static str,
        controller: &'static str,
        handler: &'static str,
        auth: &'static str,
        middleware: &'static [&'static str],
        request_type: Option<&'static str>,
    },
    Request {
        type_name: &'static str,
        model: Option<&'static str>,
        fields: &'static [InputMeta],
    },
    Slot(SlotMeta),
}

inventory::collect!(ManifestEntry);

/// Daftarkan metadata komponen Blade ke `inventory` pada waktu kompilasi (`SlotKind::Component`).
#[macro_export]
macro_rules! register_component_slot {
    ($id:expr, $desc:expr, $example:expr, $inputs:expr) => {
        $crate::meta::__inventory::submit! {
            $crate::meta::ManifestEntry::Slot($crate::meta::SlotMeta {
                id: $id,
                kind: $crate::meta::SlotKind::Component,
                description: $desc,
                example: $example,
                inputs: $inputs,
            })
        }
    };
}
