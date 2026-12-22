//! How Windows finds the Explorer add-in. The DLL (`shell/`) answers to these class ids and
//! `--register` writes them to the registry, so both take them from here.

pub const DLL_NAME: &str = "sculta_view_shell.dll";

/// Draws model thumbnails: Explorer's icons and Details pane.
pub const THUMBNAIL_CLASS: u128 = 0xF87EF0A1_5CEB_4F36_99DC_D4A7C149F5B3;
/// Shows a model in Explorer's Preview pane.
pub const PREVIEW_CLASS: u128 = 0xE916246D_BD9A_4B1C_A547_EFC5C99B13B2;

/// A class id the way the registry spells it: `{F87EF0A1-5CEB-4F36-99DC-D4A7C149F5B3}`.
pub fn guid(id: u128) -> String {
    let hex = format!("{id:032X}");
    format!(
        "{{{}-{}-{}-{}-{}}}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[test]
fn spells_class_ids_like_the_registry() {
    assert_eq!(
        guid(THUMBNAIL_CLASS),
        "{F87EF0A1-5CEB-4F36-99DC-D4A7C149F5B3}"
    );
    assert_eq!(guid(0x1), "{00000000-0000-0000-0000-000000000001}");
}
