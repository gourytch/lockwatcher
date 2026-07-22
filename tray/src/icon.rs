/// Procedurally generates a simple RGBA tray icon (a filled circle) so the app doesn't need to
/// ship a separate .ico asset.
pub fn generate_rgba(size: u32) -> Vec<u8> {
    let mut buffer = vec![0u8; (size * size * 4) as usize];
    let center = size as f32 / 2.0;
    let radius = center - 1.5;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * size + x) * 4) as usize;

            if dist <= radius {
                buffer[idx] = 0x2E; // R
                buffer[idx + 1] = 0x7D; // G
                buffer[idx + 2] = 0x32; // B
                buffer[idx + 3] = 0xFF; // A
            }
        }
    }

    buffer
}
