//! moq-mux が出力する 32 bit サイズ・1 サンプル断片だけを受け付ける。
use futures_util::io::{AsyncRead, AsyncReadExt};
use std::io;

pub(super) async fn read_box(
    reader: &mut (impl AsyncRead + Unpin),
    kind: &[u8; 4],
    buf: &mut Vec<u8>,
) -> io::Result<()> {
    let mut header = [0; 8];
    reader.read_exact(&mut header).await?;
    let size = word(&header)? as usize;
    if &header[4..] != kind || !(9..=16_777_216).contains(&size) {
        return Err(io::Error::other(format!("MP4 box 不正: {header:?}")));
    }
    buf.resize(size - 8, 0);
    reader.read_exact(buf).await
}

fn word(data: &[u8]) -> io::Result<u32> {
    let b = data
        .first_chunk()
        .ok_or_else(|| io::Error::other("MP4 値が短すぎます"))?;
    Ok(u32::from_be_bytes(*b))
}

fn child<'a>(mut data: &'a [u8], kind: &[u8; 4]) -> io::Result<&'a [u8]> {
    let mut found = None;
    while !data.is_empty() {
        let size = word(data)? as usize;
        if !(8..=data.len()).contains(&size) {
            return Err(io::Error::other("MP4 box 長が不正です"));
        }
        if &data[4..8] == kind && found.replace(&data[8..size]).is_some() {
            return Err(io::Error::other("MP4 box が重複しています"));
        }
        data = &data[size..];
    }
    found.ok_or_else(|| io::Error::other(format!("MP4 box がありません: {kind:?}")))
}

pub(super) fn marker(moof: &[u8]) -> io::Result<(u64, i64)> {
    let traf = child(moof, b"traf")?;
    let full = |data: &'_ [u8]| -> io::Result<u32> {
        word(
            data.get(4..)
                .ok_or_else(|| io::Error::other("MP4 header が短すぎます"))?,
        )
    };
    if full(child(traf, b"trun")?)? != 1 {
        return Err(io::Error::other("断片が 1 サンプルではありません"));
    }
    let seq = full(child(moof, b"mfhd")?)?;
    let stamp = match child(traf, b"tfdt")? {
        [1, 0, 0, 0, value @ ..] if value.len() == 8 => {
            i64::from_be_bytes(value.try_into().unwrap())
        }
        [0, 0, 0, 0, value @ ..] if value.len() == 4 => i64::from(word(value)?),
        _ => return Err(io::Error::other("tfdt が不正です")),
    };
    Ok((seq.into(), stamp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = (8 + body.len() as u32).to_be_bytes();
        [len.as_slice(), name, body].concat()
    }

    #[test]
    fn requires_one_sample_and_preserves_the_full_clock() {
        let clock = 932_065_038_531i64;
        let mfhd = atom(b"mfhd", &42u64.to_be_bytes());
        let tfdt = atom(b"tfdt", &[&[1, 0, 0, 0][..], &clock.to_be_bytes()].concat());
        let moof = |n: u64| {
            let trun = atom(b"trun", &n.to_be_bytes());
            let traf = atom(b"traf", &[tfdt.clone(), trun].concat());
            [mfhd.clone(), traf].concat()
        };
        assert_eq!(marker(&moof(1)).unwrap(), (42, clock));
        assert!(marker(&moof(2)).is_err());
        assert!(marker(&[mfhd.clone(), moof(1)].concat()).is_err());
        let data = moof(1);
        for end in 0..data.len() {
            assert!(marker(&data[..end]).is_err());
        }
    }
}
