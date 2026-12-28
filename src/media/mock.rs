use super::*;

const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];

fn draw(frame: &mut [u8], width: usize, height: usize, number: u64) {
    let scale = (width / 40).min(height / 9).clamp(1, 16);
    let count = (width / (4 * scale)).clamp(1, 20);
    let mut n = number;
    for i in (0..count).rev() {
        let digit = DIGITS[(n % 10) as usize];
        n /= 10;
        for (y, bits) in digit.into_iter().enumerate() {
            for row in (y + 2) * scale..((y + 3) * scale).min(height) {
                for x in 0..3 {
                    if bits & (4 >> x) == 0 {
                        continue;
                    }
                    let left = (i * 4 + x) * scale;
                    if left >= width {
                        continue;
                    }
                    let base = row * width;
                    frame[(base + left) * 3..(base + (left + scale).min(width)) * 3].fill(255);
                }
            }
        }
    }
}

fn mark(data: &mut [u8], stride: usize, number: u64, at_us: i64) {
    let bits = number as u128 | (at_us as u128) << 64;
    for (i, sample) in data.iter_mut().step_by(stride).take(128).enumerate() {
        *sample = (*sample & 0xfe) | ((bits >> i) as u8 & 1);
    }
}

pub(super) fn run(sink: &Sink, (width, height, fps): (u32, u32, u32)) {
    let video = sink.kind == Kind::Video;
    let (pattern, hz) = if video {
        let mut pattern = vec![0; width as usize * height as usize * 3];
        for row in pattern.chunks_exact_mut(width as usize * 3) {
            let (pixels, _) = row.as_chunks_mut::<3>();
            for (x, pixel) in pixels.iter_mut().enumerate() {
                let bar = 7 - (x * 8 / width as usize);
                for (channel, c) in pixel.iter_mut().enumerate() {
                    *c = if bar & (1 << channel) != 0 { 144 } else { 24 };
                }
            }
        }
        sink.open(Format::Video {
            width,
            height,
            fps: fps as f64,
        });
        (pattern, fps)
    } else {
        let mut tone = Vec::with_capacity(1920);
        for i in 0..480 {
            let sample = (4096.0 * (std::f64::consts::TAU * i as f64 / 48.).sin()) as i16;
            tone.extend_from_slice(&sample.to_le_bytes());
            tone.extend_from_slice(&sample.to_le_bytes());
        }
        sink.open(Format::Audio(Pcm {
            rate: SampleRate::Integer(48000),
            channels: 2,
            sample: SampleFormat::S16Le,
        }));
        (tone, 100)
    };
    let start = now();
    let mut number = 0u64;
    let mut tick = 0;
    while !sink.stopped() {
        let remaining = start + tick * 1_000_000 / hz as i64 - now();
        if remaining > 0 {
            std::thread::park_timeout(Duration::from_micros(remaining.min(20_000) as u64));
            continue;
        }
        let mut data = pattern.clone();
        if video {
            draw(&mut data, width as usize, height as usize, number)
        }
        let at_us = now();
        mark(&mut data, if video { 1 } else { 2 }, number, at_us);
        sink.push(at_us, data.into());
        number += 1;
        // 休止からの復帰時に過去分を一気に生成しない。
        tick = (tick + 1).max((at_us - start) * hz as i64 / 1_000_000);
    }
}

#[test]
fn marker_changes_only_the_lowest_bit_of_each_sample() {
    for stride in [1, 2] {
        let mut data = [0xff; 512];
        mark(&mut data, stride, 42, 123456);
        let read = |base| {
            (0..64).fold(0u64, |n, i: usize| {
                n | (data[(base + i) * stride] as u64 & 1) << i
            })
        };
        assert_eq!((read(0), read(64)), (42, 123456));
        for (i, &b) in data.iter().enumerate() {
            if i >= stride * 128 || i % stride != 0 {
                assert_eq!(b, 255)
            } else {
                assert!(b >= 254)
            }
        }
    }
}
