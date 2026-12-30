// Play the bundled PCM sample directly on Windows. ASYNC requires static storage.
#[cfg(any(windows, test))]
static SAMPLE: &[u8] = include_bytes!("../../src/sounds/click.wav");

#[cfg(any(windows, test))]
fn scaled(volume: u8) -> Vec<u8> {
    let mut wav = SAMPLE.to_vec();
    let start = wav.windows(4).position(|s| s == b"data").unwrap() + 8;
    for sample in wav[start..].chunks_exact_mut(2) {
        let pcm = i16::from_le_bytes([sample[0], sample[1]]);
        let value = i32::from(pcm) * i32::from(volume.min(100)) / 100;
        sample.copy_from_slice(&(value as i16).to_le_bytes());
    }
    wav
}

#[tauri::command]
pub fn play_click(volume: u8) -> bool {
    if volume == 0 {
        return true;
    }
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        extern "system" {
            fn PlaySoundW(data: *const u8, module: *mut std::ffi::c_void, flags: u32) -> i32;
        }
        const ASYNC: u32 = 1;
        const NODEFAULT: u32 = 2;
        const MEMORY: u32 = 4;
        // SAFETY: immutable RIFF bytes embedded in the executable live until exit.
        // PlaySound retains the address until playback ends. Cache at most 100
        // immutable samples so quick successive clicks cannot invalidate a buffer.
        use std::sync::OnceLock;
        static LEVELS: [OnceLock<Vec<u8>>; 101] = [const { OnceLock::new() }; 101];
        let bytes = LEVELS[volume.min(100) as usize].get_or_init(|| scaled(volume));
        unsafe {
            PlaySoundW(
                bytes.as_ptr(),
                std::ptr::null_mut(),
                ASYNC | NODEFAULT | MEMORY,
            ) != 0
        }
    }
    #[cfg(not(windows))]
    false
}

#[test]
fn click_is_audible_pcm_without_clipping() {
    assert_eq!(&SAMPLE[..4], b"RIFF");
    assert_eq!(&SAMPLE[8..12], b"WAVE");
    assert_eq!(&SAMPLE[34..36], &[16, 0]);
    let start = SAMPLE.windows(4).position(|s| s == b"data").unwrap() + 8;
    let peak = SAMPLE[start..]
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
        .max()
        .unwrap();
    assert!((24000..31000).contains(&peak));
}

#[test]
fn click_volume_adjusts_only_pcm() {
    assert_eq!(scaled(100), SAMPLE);
    assert_eq!(scaled(255), SAMPLE);
    let start = SAMPLE.windows(4).position(|s| s == b"data").unwrap() + 8;
    assert!(scaled(0)[start..].iter().all(|b| *b == 0));
    for level in [1, 25, 50, 75] {
        let wav = scaled(level);
        assert_eq!(wav[..start], SAMPLE[..start]);
        let peak = wav[start..]
            .chunks_exact(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
            .max()
            .unwrap();
        assert_eq!(u32::from(peak), 26500 * u32::from(level) / 100);
    }
}
