use super::{Error, MAX_BYTES, parse};

fn atom(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&((8 + data.len()) as u32).to_be_bytes()[..], kind, data].concat()
}

fn table(kind: &[u8; 4], words: &[u32]) -> Vec<u8> {
    atom(
        kind,
        &words
            .iter()
            .flat_map(|word| word.to_be_bytes())
            .collect::<Vec<_>>(),
    )
}

fn description() -> Vec<u8> {
    let mut visual = vec![0; 78];
    visual[7] = 1;
    visual[24..28].copy_from_slice(&[2, 0, 2, 0]);
    visual.extend(atom(
        b"avcC",
        &[1, 100, 0, 22, 255, 225, 0, 2, 103, 100, 1, 0, 1, 104],
    ));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(atom(b"avc1", &visual));
    atom(b"stsd", &stsd)
}

// Small structural fixture with two sample-to-chunk runs, interleaved padding
// and either signed offsets or an edit compensating for composition delay.
fn movie(compact: bool, signed: bool) -> Vec<u8> {
    let mut file = atom(b"ftyp", b"isom\0\0\0\0iso2");
    let start = file.len() as u32 + 8;
    file.extend(atom(b"mdat", &[0; 48]));
    let mut boxes = description();
    boxes.extend(table(b"stts", &[0, 1, 8, 2048]));
    boxes.extend(table(b"stss", &[0, 2, 1, 6]));
    if signed {
        boxes.extend(table(
            b"ctts",
            &[1 << 24, 4, 1, 0, 1, 2048, 1, (-2048_i32) as u32, 5, 0],
        ));
    } else {
        boxes.extend(table(b"ctts", &[0, 4, 1, 4096, 1, 6144, 1, 2048, 5, 4096]));
    }
    boxes.extend(table(b"stsc", &[0, 2, 1, 2, 1, 2, 3, 1]));
    if compact {
        boxes.extend(table(b"stz2", &[0, 4, 8, 0x45454545]));
        boxes.extend(table(
            b"co64",
            &[0, 3, 0, start, 0, start + 12, 0, start + 28],
        ));
    } else {
        boxes.extend(table(b"stsz", &[0, 0, 8, 4, 5, 4, 5, 4, 5, 4, 5]));
        boxes.extend(table(b"stco", &[0, 3, start, start + 12, start + 28]));
    }
    let mut media = table(b"mdhd", &[0, 0, 0, 16384, 16384, 0]);
    media.extend(atom(b"hdlr", b"\0\0\0\0\0\0\0\0vide"));
    media.extend(atom(b"minf", &atom(b"stbl", &boxes)));
    let mut track = atom(b"mdia", &media);
    if !signed {
        track.extend(atom(b"edts", &table(b"elst", &[0, 1, 1000, 4096, 65536])));
    }
    file.extend(atom(b"moov", &atom(b"trak", &track)));
    file
}

#[test]
fn b_frames_in_both_ctts_versions_and_chunk_widths() {
    for (compact, signed) in [(false, false), (true, true)] {
        let data = movie(compact, signed);
        let clip = parse(&data).unwrap();
        assert_eq!(clip.codec, "avc1.640016");
        assert_eq!(
            (clip.width, clip.height, clip.timescale, clip.duration_us),
            (512, 512, 16384, 1_000_000)
        );
        assert_eq!(clip.description[4], 255);
        assert_eq!(clip.samples.len(), 8);
        for (i, sample) in clip.samples.iter().enumerate() {
            assert_eq!(sample.size, 4 + i % 2);
            assert_eq!(sample.offset, [28, 32, 40, 44, 49, 56, 61, 65][i]);
            assert_eq!(sample.is_keyframe, matches!(i, 0 | 5));
            assert_eq!(sample.duration_us, 125000);
            assert_eq!(sample.dts_us, (i as i64 - 2 * i64::from(!signed)) * 125000);
            assert_eq!(sample.pts_us, [0, 2, 1, 3, 4, 5, 6, 7][i] * 125000);
        }
    }
}

fn change(data: &mut [u8], kind: &[u8; 4], word: usize, value: u32) {
    let pos = data.windows(4).position(|v| v == kind).unwrap() + 4 * word;
    data[pos..pos + 4].copy_from_slice(&value.to_be_bytes());
}

#[test]
fn invalid_boxes_runs_offsets_and_config_have_stable_errors() {
    use Error::*;
    let cases = [
        (b"avc1", 0, u32::from_be_bytes(*b"hvc1"), UnsupportedCodec),
        (b"stsz", 3, u32::MAX, SampleLimit),
        (b"stsz", 4, 0, InvalidTable),
        (b"stts", 3, u32::MAX, SampleLimit),
        (b"ctts", 3, 9, InvalidTable),
        (b"stsc", 6, 1, InvalidTable),
        (b"stco", 4, 29, Overlap),
        (b"stco", 3, 27, OutsideMedia),
        (b"stco", 5, 70, OutsideMedia),
        (b"stss", 4, 1, InvalidTable),
        (b"mdhd", 4, 0, InvalidTiming),
        (b"elst", 4, u32::MAX, UnsupportedEdit),
        (b"avcC", 1, 0, InvalidConfig),
        (b"ctts", 1, 2 << 24, UnsupportedVersion),
        (b"stss", 0, u32::from_be_bytes(*b"stts"), DuplicateBox),
    ];
    for (kind, word, value, expected) in cases {
        let mut data = movie(false, false);
        change(&mut data, kind, word, value);
        assert_eq!(parse(&data).unwrap_err(), expected, "{kind:?} {word}");
    }
}

#[test]
fn adversarial_lengths_depth_and_mutations_never_panic() {
    for (size, error) in [
        (0_u32, Error::InvalidBox),
        (7, Error::InvalidBox),
        (u32::MAX, Error::Truncated),
    ] {
        let mut bytes = movie(false, false);
        bytes[..4].copy_from_slice(&size.to_be_bytes());
        assert_eq!(parse(&bytes).unwrap_err(), error);
    }
    assert_eq!(
        parse(&vec![0; MAX_BYTES + 1]).unwrap_err(),
        Error::FileLimit
    );
    assert_eq!(
        parse(&atom(b"free", &[]).repeat(4097)).unwrap_err(),
        Error::BoxLimit
    );
    let mut deep = Vec::new();
    for _ in 0..100 {
        deep = atom(b"moov", &deep);
    }
    let mut parent = super::Atom::root(&deep);
    for _ in 0..8 {
        parent = parent.children(0).unwrap().single().unwrap();
    }
    assert!(matches!(parent.children(0), Err(Error::BoxLimit)));
    let mut data = movie(true, true);
    for n in 0..data.len() {
        assert!(parse(&data[..n]).is_err());
        let byte = data[n];
        for replacement in [0, 1, 127, 255] {
            data[n] = replacement;
            let _ = parse(&data);
        }
        data[n] = byte;
    }
}

#[test]
fn avc3_fixed_sizes_all_sync_and_extended_header() {
    let mut data = movie(false, false);
    change(&mut data, b"avc1", 0, u32::from_be_bytes(*b"avc3"));
    change(&mut data, b"stss", 0, u32::from_be_bytes(*b"free"));
    let tag = data.windows(4).position(|bytes| bytes == b"stsz").unwrap();
    data[tag - 4..tag + 16].copy_from_slice(&table(b"stsz", &[0, 4, 8]));
    data[tag + 16..tag + 48].copy_from_slice(&atom(b"free", &[0; 24]));
    data.extend([0, 0, 0, 1, b'f', b'r', b'e', b'e']);
    data.extend(16_u64.to_be_bytes());
    let clip = parse(&data).unwrap();
    assert_eq!(clip.codec, "avc3.640016");
    assert!(clip.samples.iter().all(|s| s.size == 4 && s.is_keyframe));
}

// Run against the original, unmodified eight-frame probes when available.
// Binary media stays out of the repository and the portable suite above.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn original_probe_packets_match_ffprobe() {
    let Some(path) = std::env::var_os("CHECKLIST_TAKE_FIXTURES") else {
        return;
    };
    for name in ["new.mp4", "old.mp4"] {
        let file = std::path::Path::new(&path).join(name);
        let output = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_packets",
                "-of",
                "json",
            ])
            .arg(&file)
            .output()
            .unwrap();
        assert!(output.status.success());
        let probe: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let clip = parse(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!((clip.width, clip.height, clip.samples.len()), (512, 512, 8));
        assert_eq!(clip.codec, "avc1.640016");
        assert_eq!(clip.duration_us, 1_000_000);
        let packets = probe["packets"].as_array().unwrap();
        assert_eq!(packets.len(), clip.samples.len());
        for (sample, packet) in clip.samples.iter().zip(packets) {
            assert_eq!(sample.dts_us, us(packet, "dts_time"));
            assert_eq!(sample.pts_us, us(packet, "pts_time"));
            assert_eq!(sample.duration_us, us(packet, "duration_time"));
            assert_eq!(sample.offset.to_string(), packet["pos"]);
            assert_eq!(sample.size.to_string(), packet["size"]);
            assert_eq!(
                sample.is_keyframe,
                packet["flags"].as_str().unwrap().contains('K')
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn us(packet: &serde_json::Value, key: &str) -> i64 {
    (packet[key].as_str().unwrap().parse::<f64>().unwrap() * 1e6).round() as i64
}
