//! Envia só o que mudou: compara blocos de 64x64 e comprime-os em JPEG.
use jpeg_encoder::{ColorType, Encoder as Jpeg, SamplingFactor};
use ra_core::proto::Rect;

const TILE: usize = 64;
const SHARP: u8 = 90;
/// Blocos reenviados de cada vez ao melhorar a nitidez com o ecrã parado.
const REFINE_TILES: usize = 64;

#[derive(Default)]
pub struct Encoder {
    pub w: usize,
    pub h: usize,
    cur: Vec<u8>,
    prev: Vec<u8>,
    /// Blocos enviados com qualidade reduzida.
    soft: Vec<bool>,
    scratch: Vec<u8>,
}

impl Encoder {
    /// A próxima imagem será enviada completa.
    pub fn reset(&mut self) {
        self.w = 0;
    }

    pub fn has_soft(&self) -> bool {
        self.soft.contains(&true)
    }

    pub fn encode(&mut self, bgra: &[u8], w: usize, h: usize, half: bool, quality: u8) -> Vec<Rect> {
        let (nw, nh) = if half { (w / 2, h / 2) } else { (w, h) };
        if half {
            halve(bgra, w, nw, nh, &mut self.cur);
        } else {
            self.cur.clear();
            self.cur.extend_from_slice(&bgra[..w * h * 4]);
        }
        let full = (nw, nh) != (self.w, self.h);
        (self.w, self.h) = (nw, nh);
        let (cols, rows) = (nw.div_ceil(TILE), nh.div_ceil(TILE));
        if full {
            self.soft = vec![false; cols * rows];
        }
        let mut dirty = vec![full; cols * rows];
        if !full {
            let stride = nw * 4;
            for y in 0..nh {
                let (a, b) = (&self.cur[y * stride..][..stride], &self.prev[y * stride..][..stride]);
                if a == b {
                    continue;
                }
                let line = &mut dirty[y / TILE * cols..][..cols];
                for (d, (a, b)) in line.iter_mut().zip(a.chunks(TILE * 4).zip(b.chunks(TILE * 4))) {
                    *d = *d || a != b;
                }
            }
        }
        for (s, d) in self.soft.iter_mut().zip(&dirty) {
            if *d {
                *s = quality < SHARP;
            }
        }
        std::mem::swap(&mut self.cur, &mut self.prev);
        self.compress(dirty, quality)
    }

    /// Reenvia com melhor qualidade uma parte do que foi enviado comprimido.
    pub fn refine(&mut self) -> Vec<Rect> {
        let mut left = REFINE_TILES;
        let mut pick = vec![false; self.soft.len()];
        for (s, p) in self.soft.iter_mut().zip(&mut pick) {
            if *s && left > 0 {
                (*s, *p) = (false, true);
                left -= 1;
            }
        }
        self.compress(pick, SHARP)
    }

    fn compress(&mut self, mut dirty: Vec<bool>, quality: u8) -> Vec<Rect> {
        let (cols, rows) = (self.w.div_ceil(TILE), self.h.div_ceil(TILE));
        let mut out = Vec::new();
        for r in 0..rows {
            let mut c = 0;
            while c < cols {
                if !dirty[r * cols + c] {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < cols && dirty[r * cols + c] {
                    c += 1;
                }
                // Estende para baixo enquanto a mesma faixa também mudou.
                let mut end = r + 1;
                while end < rows && dirty[end * cols + start..end * cols + c].iter().all(|d| *d) {
                    dirty[end * cols + start..end * cols + c].fill(false);
                    end += 1;
                }
                let (x, y) = (start * TILE, r * TILE);
                let (w, h) = ((c * TILE).min(self.w) - x, (end * TILE).min(self.h) - y);
                self.scratch.clear();
                for line in y..y + h {
                    self.scratch.extend_from_slice(&self.prev[(line * self.w + x) * 4..][..w * 4]);
                }
                let mut jpeg = Vec::with_capacity(w * h / 6 + 700);
                let mut e = Jpeg::new(&mut jpeg, quality);
                e.set_sampling_factor(if quality >= 80 { SamplingFactor::F_1_1 } else { SamplingFactor::F_2_2 });
                if e.encode(&self.scratch, w as u16, h as u16, ColorType::Bgra).is_ok() {
                    out.push(Rect { x: x as u16, y: y as u16, w: w as u16, h: h as u16, jpeg });
                }
            }
        }
        out
    }
}

fn halve(src: &[u8], w: usize, nw: usize, nh: usize, out: &mut Vec<u8>) {
    out.resize(nw * nh * 4, 0);
    for (y, line) in out.chunks_exact_mut(nw * 4).enumerate() {
        let a = &src[y * 2 * w * 4..][..nw * 8];
        let b = &src[(y * 2 + 1) * w * 4..][..nw * 8];
        for ((o, a), b) in line.chunks_exact_mut(4).zip(a.chunks_exact(8)).zip(b.chunks_exact(8)) {
            for i in 0..4 {
                o[i] = ((a[i] as u16 + a[i + 4] as u16 + b[i] as u16 + b[i + 4] as u16 + 2) / 4) as u8;
            }
        }
    }
}

/// Descodifica uma região, recusando tudo o que não bata certo com o anunciado.
pub fn decode(r: &Rect, w: u16, h: u16) -> Option<Vec<u8>> {
    use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    if r.w == 0 || r.h == 0 || r.x as u32 + r.w as u32 > w as u32 || r.y as u32 + r.h as u32 > h as u32 {
        return None;
    }
    let o = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(&r.jpeg[..], o);
    d.decode_headers().ok()?;
    let i = d.info()?;
    if (i.width, i.height) != (r.w, r.h) {
        return None;
    }
    d.decode().ok().filter(|p| p.len() == r.w as usize * r.h as usize * 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_tiles_are_sent_and_colours_survive() {
        let (w, h) = (300, 200);
        let mut img: Vec<u8> = [200u8, 100, 50, 255].repeat(w * h); // BGRA
        let mut e = Encoder::default();
        let all = e.encode(&img, w, h, false, 60);
        assert_eq!(all.iter().map(|r| r.w as usize * r.h as usize).sum::<usize>(), w * h);
        let px = decode(&all[0], w as u16, h as u16).unwrap();
        for (got, want) in px[..3].iter().zip([50i32, 100, 200]) {
            assert!((*got as i32 - want).abs() < 6, "{:?}", &px[..4]);
        }
        assert!(e.encode(&img, w, h, false, 60).is_empty());
        img[(70 * w + 130) * 4] = 0;
        let one = e.encode(&img, w, h, false, 60);
        assert_eq!(one.len(), 1);
        assert_eq!((one[0].x, one[0].y, one[0].w, one[0].h), (128, 64, 64, 64));
        assert!(e.has_soft());
        e.refine();
        assert!(!e.has_soft());
        e.encode(&img, w, h, true, 60);
        assert_eq!((e.w, e.h), (150, 100));
    }

    #[test]
    fn bad_regions_are_rejected() {
        let mut e = Encoder::default();
        let mut r = e.encode(&[0; 64 * 64 * 4], 64, 64, false, 60).remove(0);
        assert!(decode(&r, 64, 64).is_some());
        assert!(decode(&r, 32, 64).is_none());
        r.w = 32;
        assert!(decode(&r, 64, 64).is_none());
        r.jpeg = vec![1, 2, 3];
        assert!(decode(&r, 64, 64).is_none());
    }
}
