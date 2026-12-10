//! Protocole du cadrage (« Partage GPU sous Windows ») : PoolInit / FrameReady / FrameRelease,
//! plus Eos. Trames `[longueur u32][etiquette u8][charge]`, entiers petit-boutiens.
//! Aucun pixel ne transite : seules des poignees (valeurs numeriques) et des compteurs.
use crate::Res;
use std::io::{Read, Write};

#[derive(Debug, Clone)]
pub struct PoolInit {
    pub epoch: u32,
    pub luid: u64,
    pub width: u32,
    pub height: u32,
    /// 0 inconnu, 1 BT.601, 2 BT.709 (valeur lue dans le flux, sinon repli applique par le principal).
    pub matrix: u8,
    pub full_range: bool,
    pub handles: Vec<u64>,
    pub fence: u64,
    pub decoder: String,
}

#[derive(Debug, Clone)]
pub enum Msg {
    PoolInit(PoolInit),
    FrameReady { slot: u32, fence_val: u64, pts_us: i64 },
    FrameRelease { slot: u32, fence_val: u64 },
    Eos { frames: u64, handles: u32, vram: u64 },
}

fn put(v: &mut Vec<u8>, bytes: &[u8]) {
    v.extend_from_slice(bytes);
}

impl Msg {
    pub fn write(&self, w: &mut impl Write) -> Res<usize> {
        let mut b = vec![0u8; 4];
        match self {
            Msg::PoolInit(p) => {
                b.push(1);
                for x in [p.epoch, p.width, p.height] {
                    put(&mut b, &x.to_le_bytes());
                }
                put(&mut b, &p.luid.to_le_bytes());
                b.extend([p.matrix, p.full_range as u8, p.handles.len() as u8]);
                for h in p.handles.iter().chain([&p.fence]) {
                    put(&mut b, &h.to_le_bytes());
                }
                b.push(p.decoder.len().min(255) as u8);
                put(&mut b, &p.decoder.as_bytes()[..p.decoder.len().min(255)]);
            }
            Msg::FrameReady { slot, fence_val, pts_us } => {
                b.push(2);
                put(&mut b, &slot.to_le_bytes());
                put(&mut b, &fence_val.to_le_bytes());
                put(&mut b, &pts_us.to_le_bytes());
            }
            Msg::FrameRelease { slot, fence_val } => {
                b.push(3);
                put(&mut b, &slot.to_le_bytes());
                put(&mut b, &fence_val.to_le_bytes());
            }
            Msg::Eos { frames, handles, vram } => {
                b.push(4);
                put(&mut b, &frames.to_le_bytes());
                put(&mut b, &handles.to_le_bytes());
                put(&mut b, &vram.to_le_bytes());
            }
        }
        let len = (b.len() - 4) as u32;
        b[..4].copy_from_slice(&len.to_le_bytes());
        w.write_all(&b)?;
        w.flush()?;
        Ok(b.len())
    }

    /// Lit un message ; `Ok(None)` en fin de flux propre.
    pub fn read(r: &mut impl Read) -> Res<Option<(Msg, usize)>> {
        let mut l = [0u8; 4];
        if r.read(&mut l[..1])? == 0 {
            return Ok(None);
        }
        r.read_exact(&mut l[1..])?;
        let len = u32::from_le_bytes(l) as usize;
        if !(1..=4096).contains(&len) {
            return Err("trame IPC invalide".into());
        }
        let mut b = vec![0u8; len];
        r.read_exact(&mut b)?;
        let mut c = Cur(&b[1..]);
        let msg = match b[0] {
            1 => {
                let (epoch, width, height) = (c.u32()?, c.u32()?, c.u32()?);
                let luid = c.u64()?;
                let (matrix, full_range, n) = (c.u8()?, c.u8()? != 0, c.u8()? as usize);
                let mut handles = (0..=n).map(|_| c.u64()).collect::<Res<Vec<_>>>()?;
                let fence = handles.pop().ok_or("fence")?;
                let dl = c.u8()? as usize;
                let decoder = String::from_utf8_lossy(c.take(dl)?).into_owned();
                Msg::PoolInit(PoolInit { epoch, luid, width, height, matrix, full_range, handles, fence, decoder })
            }
            2 => Msg::FrameReady { slot: c.u32()?, fence_val: c.u64()?, pts_us: c.u64()? as i64 },
            3 => Msg::FrameRelease { slot: c.u32()?, fence_val: c.u64()? },
            4 => Msg::Eos { frames: c.u64()?, handles: c.u32()?, vram: c.u64()? },
            _ => return Err("etiquette IPC inconnue".into()),
        };
        Ok(Some((msg, 4 + len)))
    }
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if self.0.len() < n {
            return Err("trame IPC tronquee".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Res<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour() {
        let p = PoolInit {
            epoch: 1,
            luid: 0xAB_0000_00CD,
            width: 1920,
            height: 1080,
            matrix: 2,
            full_range: false,
            handles: vec![4, 8, 12, 16],
            fence: 20,
            decoder: "MFT test".into(),
        };
        let mut buf = Vec::new();
        for m in [
            Msg::PoolInit(p),
            Msg::FrameReady { slot: 3, fence_val: 9, pts_us: -5 },
            Msg::FrameRelease { slot: 3, fence_val: 9 },
            Msg::Eos { frames: 7, handles: 2, vram: 99 },
        ] {
            m.write(&mut buf).unwrap();
        }
        let mut r = &buf[..];
        let mut n = 0;
        while let Some((m, _)) = Msg::read(&mut r).unwrap() {
            n += 1;
            if let Msg::PoolInit(p) = m {
                assert_eq!((p.handles, p.fence, p.decoder.as_str()), (vec![4, 8, 12, 16], 20, "MFT test"));
            }
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn trame_invalide_refusee() {
        assert!(Msg::read(&mut &[255u8, 255, 255, 255, 1][..]).is_err());
        assert!(Msg::read(&mut &[1u8, 0, 0, 0, 9][..]).is_err());
    }
}
