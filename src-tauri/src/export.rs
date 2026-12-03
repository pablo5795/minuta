//! Exportar una reunión a Markdown, Word (.docx) o PDF.
//!
//! Todo pasa por una lista de bloques (títulos, párrafos, viñetas, tareas) que
//! se construye a partir del acta, el resumen, la transcripción y las notas;
//! así los tres formatos salen con la misma estructura.
//!
//! El PDF se genera aquí mismo, sin librerías: usa Helvetica, una de las
//! fuentes estándar de PDF (no hace falta incrustarla) con la codificación
//! WinAnsi, que incluye tildes, ñ, ü, ¿ y ¡.

use crate::storage::{Meta, Segment};
use anyhow::{bail, Result};
use std::fmt::Write as _;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// Nivel 1: título de cada parte (Acta, Resumen…); 2 y 3: secciones.
    Heading(u8, String),
    Para(String),
    Bullet(String),
    Task(bool, String),
    /// Línea de la transcripción: hora, hablante, texto.
    Line(String, String, String),
}

pub struct Include {
    pub acta: bool,
    pub resumen: bool,
    pub transcript: bool,
    pub notes: bool,
}

pub struct Source<'a> {
    pub meta: &'a Meta,
    pub template_name: &'a str,
    pub acta: &'a str,
    pub resumen: &'a str,
    pub transcript: &'a [Segment],
    pub notes: &'a str,
}

fn strip_inline(s: &str) -> String {
    s.replace("**", "").replace("__", "")
}

/// Convierte el Markdown sencillo del acta y el resumen en bloques.
/// `base` es el nivel que reciben los «##» (los «###» van uno por debajo).
pub fn parse_markdown(md: &str, base: u8) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Para(strip_inline(&para.join(" "))));
            para.clear();
        }
    };
    for raw in md.lines() {
        let t = raw.trim();
        if t.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if hashes > 0 && t[hashes..].starts_with(' ') {
            flush(&mut para, &mut out);
            let level = if hashes <= 2 { base } else { base + 1 };
            out.push(Block::Heading(
                level.min(3),
                strip_inline(t[hashes..].trim()),
            ));
            continue;
        }
        let item = t.strip_prefix("- ").or_else(|| t.strip_prefix("* "));
        if let Some(rest) = item {
            flush(&mut para, &mut out);
            let rest = rest.trim_start();
            if let Some(x) = rest.strip_prefix("[ ]") {
                out.push(Block::Task(false, strip_inline(x.trim())));
            } else if let Some(x) = rest
                .strip_prefix("[x]")
                .or_else(|| rest.strip_prefix("[X]"))
            {
                out.push(Block::Task(true, strip_inline(x.trim())));
            } else {
                out.push(Block::Bullet(strip_inline(rest)));
            }
            continue;
        }
        para.push(t.to_string());
    }
    flush(&mut para, &mut out);
    out
}

fn hms(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

pub fn meta_line(src: &Source) -> String {
    let m = src.meta;
    let mut parts = vec![m.created_at.format("%d/%m/%Y, %H:%M").to_string()];
    if m.duration_s >= 60.0 {
        parts.push(format!("{} min", (m.duration_s / 60.0).round() as u64));
    }
    parts.push(format!("Plantilla: {}", src.template_name));
    parts.join(" · ")
}

/// Bloques del documento completo (sin el título, que va aparte).
pub fn blocks(src: &Source, inc: &Include) -> Vec<Block> {
    let mut out = Vec::new();
    if inc.acta && !src.acta.trim().is_empty() {
        out.push(Block::Heading(1, "Acta".into()));
        out.extend(parse_markdown(src.acta, 2));
    }
    if inc.resumen && !src.resumen.trim().is_empty() {
        out.push(Block::Heading(1, "Resumen".into()));
        out.extend(parse_markdown(src.resumen, 2));
    }
    if inc.transcript && !src.transcript.is_empty() {
        out.push(Block::Heading(1, "Transcripción".into()));
        for s in src.transcript {
            let who = if s.speaker == "yo" {
                &src.meta.speakers.yo
            } else {
                &src.meta.speakers.otros
            };
            out.push(Block::Line(hms(s.start), who.clone(), s.text.clone()));
        }
    }
    if inc.notes && !src.notes.trim().is_empty() {
        out.push(Block::Heading(1, "Mis notas".into()));
        out.extend(parse_markdown(src.notes, 2));
    }
    out
}

/// Nombre de fichero seguro a partir del título.
pub fn file_stem(meta: &Meta) -> String {
    let title: String = meta
        .title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " -_.,()".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title.trim_matches(|c: char| c == '.' || c == '-' || c == ' ');
    let title: String = title.chars().take(80).collect();
    format!(
        "{} {}",
        meta.created_at.format("%Y-%m-%d"),
        if title.is_empty() { "Reunión" } else { &title }
    )
}

pub fn export(src: &Source, inc: &Include, format: &str, path: &Path) -> Result<()> {
    let body = blocks(src, inc);
    if body.is_empty() {
        bail!("No hay nada que exportar con las opciones elegidas");
    }
    let title = &src.meta.title;
    let meta = meta_line(src);
    match format {
        "md" => std::fs::write(path, to_markdown(title, &meta, &body))?,
        "docx" => to_docx(title, &meta, &body, path)?,
        "pdf" => std::fs::write(path, to_pdf(title, &meta, &body))?,
        _ => bail!("Formato desconocido: {format}"),
    }
    Ok(())
}

// ------------------------------------------------------------------ Markdown

pub fn to_markdown(title: &str, meta: &str, body: &[Block]) -> String {
    let mut s = format!("# {title}\n\n_{meta}_\n");
    for b in body {
        match b {
            Block::Heading(1, t) => write!(s, "\n## {t}\n\n").unwrap(),
            Block::Heading(2, t) => write!(s, "\n### {t}\n\n").unwrap(),
            Block::Heading(_, t) => write!(s, "\n#### {t}\n\n").unwrap(),
            Block::Para(t) => write!(s, "{t}\n\n").unwrap(),
            Block::Bullet(t) => writeln!(s, "- {t}").unwrap(),
            Block::Task(done, t) => {
                writeln!(s, "- [{}] {t}", if *done { "x" } else { " " }).unwrap()
            }
            Block::Line(time, who, t) => write!(s, "**[{time}] {who}:** {t}\n\n").unwrap(),
        }
    }
    // Una sola línea en blanco entre bloques y final limpio.
    let mut clean = String::new();
    let mut blank = 0;
    for line in s.lines() {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        clean.push_str(line);
        clean.push('\n');
    }
    clean.trim_end().to_string() + "\n"
}

// ------------------------------------------------------------------ Word

fn to_docx(title: &str, meta: &str, body: &[Block], path: &Path) -> Result<()> {
    use docx_rs::*;
    let font = RunFonts::new()
        .ascii("Calibri")
        .hi_ansi("Calibri")
        .cs("Calibri")
        .east_asia("Calibri");
    let gap = |after: u32| LineSpacing::new().after(after);
    let mut doc = Docx::new().default_fonts(font).default_size(22);

    doc = doc
        .add_paragraph(
            Paragraph::new()
                .add_run(Run::new().add_text(title).bold().size(36))
                .line_spacing(gap(60)),
        )
        .add_paragraph(
            Paragraph::new()
                .add_run(Run::new().add_text(meta).size(20).color("52525B"))
                .line_spacing(gap(240)),
        );

    for b in body {
        let p = match b {
            Block::Heading(1, t) => Paragraph::new()
                .add_run(Run::new().add_text(t).bold().size(30))
                .line_spacing(LineSpacing::new().before(360).after(120)),
            Block::Heading(2, t) => Paragraph::new()
                .add_run(Run::new().add_text(t).bold().size(25))
                .line_spacing(LineSpacing::new().before(240).after(80)),
            Block::Heading(_, t) => Paragraph::new()
                .add_run(Run::new().add_text(t).bold().size(23))
                .line_spacing(LineSpacing::new().before(200).after(60)),
            Block::Para(t) => Paragraph::new()
                .add_run(Run::new().add_text(t))
                .line_spacing(gap(140)),
            Block::Bullet(t) => Paragraph::new()
                .add_run(Run::new().add_text(format!("•\t{t}")))
                .indent(Some(360), Some(SpecialIndentType::Hanging(360)), None, None)
                .line_spacing(gap(60)),
            Block::Task(done, t) => {
                let run = Run::new().add_text(format!("{}\t{t}", if *done { "☑" } else { "☐" }));
                Paragraph::new()
                    .add_run(if *done { run.color("71717A") } else { run })
                    .indent(Some(360), Some(SpecialIndentType::Hanging(360)), None, None)
                    .line_spacing(gap(60))
            }
            Block::Line(time, who, t) => Paragraph::new()
                .add_run(
                    Run::new()
                        .add_text(format!("{time}  "))
                        .size(18)
                        .color("71717A"),
                )
                .add_run(Run::new().add_text(format!("{who}: ")).bold())
                .add_run(Run::new().add_text(t))
                .line_spacing(gap(100)),
        };
        doc = doc.add_paragraph(p);
    }
    let file = std::fs::File::create(path)?;
    doc.build().pack(file)?;
    Ok(())
}

// ------------------------------------------------------------------ PDF

mod metrics {
    pub const HELVETICA: [u16; 256] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556,
        556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667,
        722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611,
        722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278,
        556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500,
        500, 500, 334, 260, 334, 584, 761, 556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667,
        333, 1000, 0, 611, 0, 0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0,
        500, 667, 278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333,
        400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611, 667, 667,
        667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278, 722, 722, 778, 778,
        778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611, 556, 556, 556, 556, 556, 556,
        889, 500, 556, 556, 556, 556, 278, 278, 278, 278, 556, 556, 556, 556, 556, 556, 556, 584,
        611, 556, 556, 556, 556, 500, 556, 500,
    ];

    pub const HELVETICA_BOLD: [u16; 256] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556,
        556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722,
        722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611,
        722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333,
        611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556,
        556, 500, 389, 280, 389, 584, 761, 556, 0, 278, 556, 500, 1000, 556, 556, 333, 1000, 667,
        333, 1000, 0, 611, 0, 0, 278, 278, 500, 500, 350, 556, 1000, 333, 1000, 556, 333, 944, 0,
        500, 667, 278, 333, 556, 556, 556, 556, 280, 556, 333, 737, 370, 556, 584, 333, 737, 333,
        400, 584, 333, 333, 333, 611, 556, 278, 333, 333, 365, 556, 834, 834, 834, 611, 722, 722,
        722, 722, 722, 722, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278, 722, 722, 778, 778,
        778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611, 556, 556, 556, 556, 556, 556,
        889, 556, 556, 556, 556, 556, 278, 278, 278, 278, 611, 611, 611, 611, 611, 611, 611, 584,
        611, 611, 611, 611, 611, 556, 611, 556,
    ];
}

/// Carácter Unicode → byte de Windows-1252 (la codificación WinAnsi de PDF).
fn cp1252(c: char) -> u8 {
    let u = c as u32;
    match u {
        0x20..=0x7E | 0xA0..=0xFF => u as u8,
        0x20AC => 0x80,
        0x201A => 0x82,
        0x0192 => 0x83,
        0x201E => 0x84,
        0x2026 => 0x85,
        0x2020 => 0x86,
        0x2021 => 0x87,
        0x02C6 => 0x88,
        0x2030 => 0x89,
        0x0160 => 0x8A,
        0x2039 => 0x8B,
        0x0152 => 0x8C,
        0x017D => 0x8E,
        0x2018 => 0x91,
        0x2019 => 0x92,
        0x201C => 0x93,
        0x201D => 0x94,
        0x2022 => 0x95,
        0x2013 => 0x96,
        0x2014 => 0x97,
        0x02DC => 0x98,
        0x2122 => 0x99,
        0x0161 => 0x9A,
        0x203A => 0x9B,
        0x0153 => 0x9C,
        0x017E => 0x9E,
        0x0178 => 0x9F,
        0x09 | 0x0A | 0x0D => b' ',
        _ => b'?',
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Font {
    Regular,
    Bold,
}

fn text_width(s: &str, font: Font, size: f32) -> f32 {
    let table = match font {
        Font::Regular => &metrics::HELVETICA,
        Font::Bold => &metrics::HELVETICA_BOLD,
    };
    s.chars()
        .map(|c| table[cp1252(c) as usize] as f32)
        .sum::<f32>()
        * size
        / 1000.0
}

/// Parte un texto en líneas que caben en `width` puntos.
fn wrap(text: &str, font: Font, size: f32, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if text_width(&candidate, font, size) <= width {
            cur = candidate;
            continue;
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        // Palabras más largas que la línea (por ejemplo, una URL): se cortan.
        let mut piece = String::new();
        for c in word.chars() {
            piece.push(c);
            if text_width(&piece, font, size) > width {
                piece.pop();
                lines.push(std::mem::take(&mut piece));
                piece.push(c);
            }
        }
        cur = piece;
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn pdf_string(s: &str) -> String {
    let mut out = String::from("(");
    for c in s.chars() {
        match cp1252(c) {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            b if b < 0x80 => out.push(b as char),
            b => write!(out, "\\{:03o}", b).unwrap(),
        }
    }
    out.push(')');
    out
}

const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN: f32 = 56.0;
const TEXT_W: f32 = PAGE_W - 2.0 * MARGIN;

struct Layout {
    pages: Vec<String>,
    cur: String,
    y: f32,
}

impl Layout {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            cur: String::new(),
            y: PAGE_H - MARGIN,
        }
    }
    fn ensure(&mut self, h: f32) {
        if self.y - h < MARGIN + 20.0 {
            self.pages.push(std::mem::take(&mut self.cur));
            self.y = PAGE_H - MARGIN;
        }
    }
    fn text(&mut self, x: f32, s: &str, font: Font, size: f32, gray: f32) {
        let f = if font == Font::Bold { "F2" } else { "F1" };
        writeln!(
            self.cur,
            "BT /{f} {size} Tf {gray} g {x:.2} {:.2} Td {} Tj ET",
            self.y,
            pdf_string(s)
        )
        .unwrap();
    }
    /// Párrafo con sangría `indent` y, opcionalmente, un prefijo en negrita.
    #[allow(clippy::too_many_arguments)]
    fn para(
        &mut self,
        indent: f32,
        lead: Option<(&str, f32)>,
        text: &str,
        font: Font,
        size: f32,
        gray: f32,
        after: f32,
    ) {
        let leading = size * 1.4;
        let lead_w = lead
            .map(|(l, _)| text_width(l, Font::Bold, size) + 4.0)
            .unwrap_or(0.0);
        let lines = wrap(text, font, size, TEXT_W - indent - lead_w);
        for (i, line) in lines.iter().enumerate() {
            self.ensure(leading);
            self.y -= leading;
            if i == 0 {
                if let Some((l, lg)) = lead {
                    self.text(MARGIN + indent, l, Font::Bold, size, lg);
                }
            }
            self.text(MARGIN + indent + lead_w, line, font, size, gray);
        }
        self.y -= after;
    }
    fn checkbox(&mut self, x: f32, size: f32, done: bool) {
        let s = size * 0.7;
        let y = self.y - 1.0;
        writeln!(self.cur, "0.45 G 0.8 w {x:.2} {y:.2} {s:.2} {s:.2} re S").unwrap();
        if done {
            writeln!(
                self.cur,
                "0.25 g {:.2} {:.2} {:.2} {:.2} re f",
                x + 2.0,
                y + 2.0,
                s - 4.0,
                s - 4.0
            )
            .unwrap();
        }
    }
}

pub fn to_pdf(title: &str, meta: &str, body: &[Block]) -> Vec<u8> {
    let mut l = Layout::new();
    l.para(0.0, None, title, Font::Bold, 20.0, 0.1, 2.0);
    l.para(0.0, None, meta, Font::Regular, 10.0, 0.4, 14.0);

    let mut prev_list = false;
    for b in body {
        let is_list = matches!(b, Block::Bullet(_) | Block::Task(..));
        if prev_list && !is_list {
            l.y -= 6.0;
        }
        match b {
            Block::Heading(level, t) => {
                let (size, before) = match level {
                    1 => (15.0, 16.0),
                    2 => (12.5, 10.0),
                    _ => (11.5, 8.0),
                };
                // Que el título no se quede solo al final de la página.
                l.ensure(before + size * 1.4 + 30.0);
                l.y -= before;
                l.para(0.0, None, t, Font::Bold, size, 0.1, 2.0);
                if *level == 1 {
                    writeln!(
                        l.cur,
                        "0.85 G 0.6 w {MARGIN} {:.2} m {:.2} {:.2} l S",
                        l.y - 2.0,
                        PAGE_W - MARGIN,
                        l.y - 2.0
                    )
                    .unwrap();
                    l.y -= 8.0;
                }
            }
            Block::Para(t) => l.para(0.0, None, t, Font::Regular, 10.5, 0.15, 6.0),
            Block::Bullet(t) => {
                l.ensure(15.0);
                let y0 = l.y;
                l.para(14.0, None, t, Font::Regular, 10.5, 0.15, 2.0);
                let save = l.y;
                l.y = y0 - 10.5 * 1.4;
                if l.y > save - 1.0 {
                    l.text(MARGIN + 3.0, "•", Font::Regular, 10.5, 0.15);
                }
                l.y = save;
            }
            Block::Task(done, t) => {
                l.ensure(15.0);
                let y0 = l.y;
                let gray = if *done { 0.5 } else { 0.15 };
                l.para(16.0, None, t, Font::Regular, 10.5, gray, 3.0);
                let save = l.y;
                l.y = y0 - 10.5 * 1.4;
                if l.y > save - 1.0 {
                    l.checkbox(MARGIN + 2.0, 10.5, *done);
                }
                l.y = save;
            }
            Block::Line(time, who, t) => {
                let lead = format!("{time}  {who}:");
                l.para(0.0, Some((&lead, 0.1)), t, Font::Regular, 10.0, 0.15, 5.0);
            }
        }
        prev_list = is_list;
    }
    l.pages.push(std::mem::take(&mut l.cur));

    // Pie con número de página.
    let total = l.pages.len();
    for (i, page) in l.pages.iter_mut().enumerate() {
        let footer = format!("{title} · Página {} de {total}", i + 1);
        let w = text_width(&footer, Font::Regular, 8.0);
        writeln!(
            page,
            "BT /F1 8 Tf 0.5 g {:.2} 30 Td {} Tj ET",
            PAGE_W - MARGIN - w,
            pdf_string(&footer)
        )
        .unwrap();
    }
    assemble(title, &l.pages)
}

fn utf16_hex(s: &str) -> String {
    let mut out = String::from("<FEFF");
    for u in s.encode_utf16() {
        write!(out, "{u:04X}").unwrap();
    }
    out.push('>');
    out
}

/// Monta el fichero PDF: catálogo, páginas, fuentes, contenidos y tabla xref.
fn assemble(title: &str, pages: &[String]) -> Vec<u8> {
    let n = pages.len();
    // Objetos: 1 catálogo, 2 árbol de páginas, 3-4 fuentes, 5 info, y luego
    // por cada página su objeto Page y su contenido.
    let mut objs: Vec<String> = Vec::new();
    objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 6 + i * 2)).collect();
    objs.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {n} >>",
        kids.join(" ")
    ));
    objs.push(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    );
    objs.push(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
            .into(),
    );
    objs.push(format!(
        "<< /Title {} /Producer (Minuta) >>",
        utf16_hex(title)
    ));
    for (i, content) in pages.iter().enumerate() {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}] \
             /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R >>",
            7 + i * 2
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ));
    }

    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    for off in offsets {
        // Cada entrada de la tabla xref mide exactamente 20 bytes, con este salto.
        #[allow(clippy::write_with_newline)]
        write!(tail, "{off:010} 00000 n \n").unwrap();
    }
    write!(
        tail,
        "trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objs.len() + 1
    )
    .unwrap();
    out.extend_from_slice(tail.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Speakers;

    fn meta() -> Meta {
        Meta {
            id: "x".into(),
            title: "Revisión con cliente: «Talleres» ñ/¿?".into(),
            created_at: chrono::Local::now(),
            duration_s: 1500.0,
            status: crate::storage::Status::Ready,
            error: None,
            speakers: Speakers {
                yo: "Pablo".into(),
                otros: "Lucía".into(),
            },
            edited: false,
            template_id: None,
            summary_length: "completo".into(),
            docs_stale: false,
            docs_error: None,
        }
    }

    #[test]
    fn markdown_parsing() {
        let b = parse_markdown("## Resumen\nUna **frase**\nque sigue.\n\n## Tareas\n- [ ] Hacer A\n- [x] Hecha\n* Viñeta\n### Sub", 2);
        assert_eq!(b[0], Block::Heading(2, "Resumen".into()));
        assert_eq!(b[1], Block::Para("Una frase que sigue.".into()));
        assert_eq!(b[3], Block::Task(false, "Hacer A".into()));
        assert_eq!(b[4], Block::Task(true, "Hecha".into()));
        assert_eq!(b[5], Block::Bullet("Viñeta".into()));
        assert_eq!(b[6], Block::Heading(3, "Sub".into()));
    }

    #[test]
    fn wraps_within_width() {
        let text = "La integración con el servicio de correo sigue bloqueada por las credenciales de pruebas, \
                    así que se acuerda priorizar el error de fechas del listado antes de la demo del jueves.";
        for line in wrap(text, Font::Regular, 10.5, 200.0) {
            assert!(text_width(&line, Font::Regular, 10.5) <= 200.0, "{line}");
        }
        let long = "x".repeat(300);
        assert!(wrap(&long, Font::Regular, 10.0, 100.0).len() > 3);
    }

    #[test]
    fn file_stem_is_safe() {
        let m = meta();
        let s = file_stem(&m);
        assert!(
            !s.contains(':') && !s.contains('/') && !s.contains('?'),
            "{s}"
        );
        assert!(s.contains("Revisión con cliente"));
    }

    #[test]
    fn exports_all_formats() {
        let m = meta();
        let segs: Vec<Segment> = (0..120)
            .map(|i| Segment {
                start: i as f64 * 7.0,
                end: i as f64 * 7.0 + 5.0,
                speaker: if i % 2 == 0 {
                    "yo".into()
                } else {
                    "otros".into()
                },
                text: format!(
                    "Frase {i}: ¿Qué tal? Año, pingüino, «comillas» — y (paréntesis) con \\barra."
                ),
            })
            .collect();
        let src = Source {
            meta: &m,
            template_name: "Reunión con cliente",
            acta: "## Resumen\nTodo bien.\n\n## Tareas\n- [ ] Enviar presupuesto — Pablo · viernes\n- [x] Revisar contrato",
            resumen: "### Contexto\nReunión de seguimiento.",
            transcript: &segs,
            notes: "Recordar el descuento",
        };
        let all = Include {
            acta: true,
            resumen: true,
            transcript: true,
            notes: true,
        };
        let dir = std::env::temp_dir().join(format!("minuta-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["md", "docx", "pdf"] {
            let p = dir.join(format!("prueba.{f}"));
            export(&src, &all, f, &p).unwrap();
            assert!(std::fs::metadata(&p).unwrap().len() > 500, "{f} vacío");
        }
        let md = std::fs::read_to_string(dir.join("prueba.md")).unwrap();
        assert!(md.starts_with("# Revisión con cliente"));
        assert!(md.contains("- [ ] Enviar presupuesto") && md.contains("**[00:00:07] Lucía:**"));
        let none = Include {
            acta: false,
            resumen: false,
            transcript: false,
            notes: false,
        };
        assert!(export(&src, &none, "pdf", &dir.join("x.pdf")).is_err());
        println!("ficheros en {}", dir.display());
    }
}
