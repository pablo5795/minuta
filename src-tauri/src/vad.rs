//! Detección sencilla de voz por energía.
//!
//! Whisper "alucina" frases cuando le pasas silencio largo (en español es
//! típico "Subtítulos realizados por la comunidad de Amara.org"). Para evitarlo
//! solo se transcriben los tramos con sonido, agrupados en ventanas.

const SR: usize = 16_000;
const FRAME: usize = SR * 30 / 1000; // 30 ms

/// Tramos (inicio, fin) en muestras donde hay sonido por encima del ruido de fondo.
pub fn speech_regions(samples: &[f32]) -> Vec<(usize, usize)> {
    if samples.len() < FRAME {
        return Vec::new();
    }
    let rms: Vec<f32> = samples
        .chunks(FRAME)
        .map(|f| (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt())
        .collect();

    // Ruido de fondo = percentil 20 de la energía.
    let mut sorted = rms.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let floor = sorted[sorted.len() / 5];
    let threshold = (floor * 3.0).max(0.004);

    let mut regions: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &e) in rms.iter().enumerate() {
        match (e > threshold, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                regions.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        regions.push((s, rms.len()));
    }

    // Une los tramos separados por menos de 0,8 s y descarta los de menos de 0,25 s.
    let max_gap = 800 / 30;
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for r in regions {
        match merged.last_mut() {
            Some(last) if r.0 - last.1 <= max_gap => last.1 = r.1,
            _ => merged.push(r),
        }
    }
    let min_len = 250 / 30;
    let pad = 250 / 30;
    merged
        .into_iter()
        .filter(|(s, e)| e - s >= min_len)
        .map(|(s, e)| {
            let a = s.saturating_sub(pad) * FRAME;
            let b = ((e + pad) * FRAME).min(samples.len());
            (a, b)
        })
        .collect()
}

/// Trozo del audio original copiado al audio compacto.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    pub compact_start: usize,
    pub orig_start: usize,
    pub len: usize,
}

/// Junta los tramos con voz en un único audio, separados por `gap` muestras de
/// silencio. Whisper trabaja en bloques de 30 s: así no se gasta un bloque
/// entero en cada frase suelta ni en los silencios.
pub fn compact(samples: &[f32], regions: &[(usize, usize)], gap: usize) -> (Vec<f32>, Vec<Piece>) {
    let mut out = Vec::new();
    let mut pieces = Vec::new();
    for &(a, b) in regions {
        if !out.is_empty() {
            out.extend(std::iter::repeat_n(0.0, gap));
        }
        pieces.push(Piece {
            compact_start: out.len(),
            orig_start: a,
            len: b - a,
        });
        out.extend_from_slice(&samples[a..b]);
    }
    (out, pieces)
}

/// Pasa una posición del audio compacto (en muestras) a la del audio original.
pub fn to_original(pieces: &[Piece], pos: usize) -> usize {
    let idx = match pieces.binary_search_by(|p| p.compact_start.cmp(&pos)) {
        Ok(i) => i,
        Err(0) => 0,
        Err(i) => i - 1,
    };
    match pieces.get(idx) {
        Some(p) => p.orig_start + (pos - p.compact_start.min(pos)).min(p.len),
        None => pos,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(secs: f32, amp: f32) -> Vec<f32> {
        (0..(secs * SR as f32) as usize)
            .map(|i| (i as f32 * 200.0 * std::f32::consts::TAU / SR as f32).sin() * amp)
            .collect()
    }

    #[test]
    fn finds_speech_between_silences() {
        let mut a = vec![0.0; SR * 5];
        a.extend(tone(2.0, 0.3));
        a.extend(vec![0.0; SR * 10]);
        a.extend(tone(1.0, 0.3));
        a.extend(vec![0.0; SR * 3]);
        let r = speech_regions(&a);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!((r[0].0 as f32 / SR as f32 - 4.75).abs() < 0.1);
        assert!((r[1].1 as f32 / SR as f32 - 18.25).abs() < 0.1);
    }

    #[test]
    fn silence_gives_nothing() {
        assert!(speech_regions(&vec![0.0; SR * 20]).is_empty());
    }

    #[test]
    fn compact_removes_silence_and_maps_back() {
        let samples: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let (c, pieces) = compact(&samples, &[(10, 20), (50, 55)], 3);
        assert_eq!(c.len(), 10 + 3 + 5);
        assert_eq!(c[0], 10.0);
        assert_eq!(c[13], 50.0);
        assert_eq!(to_original(&pieces, 0), 10);
        assert_eq!(to_original(&pieces, 9), 19);
        assert_eq!(to_original(&pieces, 11), 20); // en el hueco: final del trozo anterior
        assert_eq!(to_original(&pieces, 14), 51);
        assert_eq!(to_original(&pieces, 18), 55);
    }
}
