use super::*;

#[test]
fn frame_bytes_needed_rejects_narrow_stride_zero_height_and_overflow() {
    assert_eq!(frame_bytes_needed(3, 2, 12, 4), Some(24));
    assert_eq!(frame_bytes_needed(3, 2, 16, 4), Some(28));
    assert_eq!(frame_bytes_needed(3, 2, 8, 4), None);
    assert_eq!(frame_bytes_needed(3, 0, 12, 4), None);
    assert_eq!(frame_bytes_needed(1, 3, usize::MAX, 4), None);
}

/// Where glycin works, a picture comes back whole, and one larger than allowed is
/// refused before it is decoded.
#[test]
fn glycin_decodes_in_its_sandbox() {
    let Some(glycin) = get() else {
        eprintln!("glycin is not available here; nothing to test");
        return;
    };
    let png = gdk::MemoryTexture::new(
        3,
        2,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(vec![0x80u8; 3 * 2 * 4]),
        12,
    )
    .save_to_png_bytes();
    let texture = glycin.load_bytes(&png, 100, None).unwrap();
    assert_eq!((texture.width(), texture.height()), (3, 2));
    assert!(matches!(
        glycin.load_bytes(&png, 5, None),
        Err(Refused::File(_))
    ));
    assert!(glycin.handles("image/png"));
    assert!(!glycin.handles("video/webm"));
}
