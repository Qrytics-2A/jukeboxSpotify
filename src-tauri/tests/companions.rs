use std::collections::HashSet;
use std::io::Cursor;

#[test]
fn every_variant_has_complete_frames() {
    let groups: Vec<Vec<serde_json::Value>> =
        serde_json::from_str(include_str!("../../src/variants.json")).unwrap();
    assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [11, 9, 5]);
    let png = png::Decoder::new(Cursor::new(include_bytes!("../../src/companions.png")));
    let mut reader = png.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (2048, 3840));
    let mut unique = HashSet::new();
    for row in 0..30 {
        let mut frames = HashSet::new();
        for index in 0..16 {
            let mut frame = Vec::new();
            for y in 0..128 {
                let start = ((row * 128 + y) * 2048 + index * 128) * 4;
                frame.extend_from_slice(&pixels[start..start + 512]);
            }
            assert!(frame.chunks_exact(4).filter(|c| c[3] > 0).count() > 500);
            assert!(frame.chunks_exact(4).enumerate().all(|(i, p)| p[3] == 0
                || (i % 128 > 0 && i % 128 < 127 && i / 128 > 0 && i / 128 < 127)));
            if index == 0 {
                assert!(
                    unique.insert(frame.clone()),
                    "duplicate texture at row {row}"
                );
            }
            frames.insert(frame);
        }
        if row < 25 {
            assert!(frames.len() > 1, "missing movement in row {row}");
        } else {
            assert_eq!(frames.len(), 1);
        }
    }
}

#[test]
fn locomotion_and_collar_masks_match_every_frame() {
    fn decode(data: &[u8]) -> Vec<u8> {
        let mut reader = png::Decoder::new(Cursor::new(data)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        pixels
    }
    for (sheet, dye, rows) in [
        (
            &include_bytes!("../../src/watch.png")[..],
            &include_bytes!("../../src/watch-collars.png")[..],
            20,
        ),
        (
            &include_bytes!("../../src/chase.png")[..],
            &include_bytes!("../../src/chase-collars.png")[..],
            20,
        ),
        (
            &include_bytes!("../../src/companions.png")[..],
            &include_bytes!("../../src/collars.png")[..],
            30,
        ),
        (
            &include_bytes!("../../src/motion.png")[..],
            &include_bytes!("../../src/moving-collars.png")[..],
            25,
        ),
    ] {
        let rgba = decode(sheet);
        let mask = decode(dye);
        assert_eq!(mask.len(), rows * 128 * 2048 * 2);
        assert_eq!(rgba.len(), mask.len() * 2);
        for row in 0..rows {
            let mut poses = HashSet::new();
            for frame in 0..16 {
                let mut collar = 0;
                let mut pose = Vec::new();
                for y in 0..128 {
                    let i = (row * 128 + y) * 2048 + frame * 128;
                    pose.extend_from_slice(&rgba[4 * i..4 * (i + 128)]);
                    for p in i..i + 128 {
                        if mask[2 * p + 1] > 0 {
                            assert_eq!(rgba[4 * p + 3], 255);
                            assert!(rgba[4 * p] > rgba[4 * p + 1]);
                            collar += 1;
                        }
                    }
                }
                assert_eq!(collar > 0, (11..20).contains(&row));
                poses.insert(pose);
            }
            if rows <= 25 {
                assert!(poses.len() >= 6, "too few motion frames in {row}");
            }
        }
    }
}
