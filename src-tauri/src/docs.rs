//! Generación del acta y del resumen a partir de la transcripción.

use crate::llm::{context_tokens, Llm};
use crate::storage::{self, Meta, Segment, Speakers};
use crate::templates::{SectionKind, Template};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;

/// Caracteres de transcripción que caben de una vez con un contexto de
/// `context` tokens. El español sale a unos 3,5 caracteres por token; se deja
/// sitio para las instrucciones y la respuesta.
pub fn max_input_chars(context: usize) -> usize {
    (context - 2_600) * 3
}

fn system_prompt(sp: &Speakers) -> String {
    format!(
        "Eres un asistente que redacta actas y resúmenes de reuniones en español de España. \
         Usa solo la información de la transcripción y de las notas: no inventes nombres, cifras, \
         fechas, plazos ni acuerdos. Si algo no se dijo, no lo pongas. La transcripción es automática \
         y puede tener errores; interpreta el sentido sin copiar los fallos. \
         «{}» es la persona que ha grabado la reunión; «{}» agrupa al resto de participantes \
         (pueden ser varias personas). Escribe con frases claras y sin relleno.",
        sp.yo, sp.otros
    )
}

fn hms(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

pub fn transcript_lines(segments: &[Segment], sp: &Speakers) -> Vec<String> {
    segments
        .iter()
        .map(|s| {
            let who = if s.speaker == "yo" { &sp.yo } else { &sp.otros };
            format!("[{}] {}: {}", hms(s.start), who, s.text.trim())
        })
        .collect()
}

/// Agrupa líneas en trozos de como mucho `max` caracteres sin partir ninguna línea.
pub fn chunk_lines(lines: &[String], max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for l in lines {
        if !cur.is_empty() && cur.len() + l.len() + 1 > max {
            out.push(std::mem::take(&mut cur));
        }
        cur.push_str(l);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Quita bloques de código, razonamientos <think> y espacios sobrantes.
pub fn clean(text: &str) -> String {
    let mut t = text.to_string();
    while let (Some(a), Some(b)) = (t.find("<think>"), t.find("</think>")) {
        if b < a {
            break;
        }
        t.replace_range(a..b + "</think>".len(), "");
    }
    let t = t.trim();
    let t = t
        .strip_prefix("```markdown")
        .or_else(|| t.strip_prefix("```md"))
        .or_else(|| t.strip_prefix("```"))
        .unwrap_or(t);
    let t = t.strip_suffix("```").unwrap_or(t);
    t.trim().to_string()
}

/// Deja el acta empezando en el primer encabezado y con las tareas como casillas.
pub fn normalize_acta(text: &str, template: &Template) -> String {
    let text = clean(text);
    let start = text.find("## ").unwrap_or(0);
    let mut out = Vec::new();
    let mut in_tasks = false;
    for line in text[start..].lines() {
        if let Some(h) = line.strip_prefix("## ") {
            let name = storage::normalize(h.trim().trim_matches(['*', ':']));
            in_tasks = template
                .sections
                .iter()
                .any(|s| s.kind == SectionKind::Tasks && storage::normalize(&s.name) == name);
            out.push(format!("## {}", h.trim().trim_matches(['*', ':']).trim()));
            continue;
        }
        let trimmed = line.trim_start();
        if in_tasks {
            if let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            {
                let rest = rest.trim_start();
                if !rest.starts_with("[ ]") && !rest.starts_with("[x]") && !rest.starts_with("[X]")
                {
                    out.push(format!("- [ ] {rest}"));
                    continue;
                }
                out.push(format!("- {}", rest.replacen("[X]", "[x]", 1)));
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("* ") {
            out.push(format!("- {rest}"));
            continue;
        }
        out.push(line.trim_end().to_string());
    }
    out.join("\n").trim().to_string()
}

pub fn acta_instruction(t: &Template) -> String {
    let mut s = String::from(
        "Redacta el acta de la reunión en Markdown con exactamente estas secciones, en este orden, \
         cada una con un encabezado de nivel 2 (##) con el nombre tal cual:\n\n",
    );
    for sec in &t.sections {
        let how = match sec.kind {
            SectionKind::Text => "un párrafo breve",
            SectionKind::List => "lista con viñetas «- »",
            SectionKind::Tasks => "lista de tareas, una por línea, con el formato «- [ ] tarea — responsable · plazo» (quita responsable o plazo si no se dijeron)",
        };
        if sec.description.trim().is_empty() {
            s.push_str(&format!("## {}\n({how})\n\n", sec.name));
        } else {
            s.push_str(&format!(
                "## {}\n({}; {how})\n\n",
                sec.name,
                sec.description.trim()
            ));
        }
    }
    s.push_str(
        "Reglas: si una sección no tiene contenido, escribe «Ninguno.» debajo; en una reunión corta \
         lo normal es que casi todas las secciones queden así. No rellenes con suposiciones. \
         No añadas texto antes de la primera sección ni después de la última. \
         No uses negritas en los encabezados.",
    );
    if !t.instructions.trim().is_empty() {
        s.push_str(&format!(
            "\nIndicaciones de esta plantilla: {}",
            t.instructions.trim()
        ));
    }
    s
}

/// Palabras que tiene la transcripción más las notas.
pub fn source_words(lines: &[String], notes: &str) -> usize {
    lines
        .iter()
        .map(|l| l.split_whitespace().count().saturating_sub(2))
        .sum::<usize>()
        + notes.split_whitespace().count()
}

/// Extensión máxima del resumen: la elegida, pero nunca más que lo que da
/// de sí la reunión, para que el modelo no rellene con cosas inventadas.
pub fn summary_budget(length: &str, words: usize) -> usize {
    let max = match length {
        "breve" => 150,
        "detallado" => 1_000,
        _ => 450,
    };
    max.min(words * 3 / 5).max(15)
}

pub fn summary_instruction(length: &str, words: usize) -> String {
    let budget = summary_budget(length, words);
    let shape = if budget < 120 {
        "uno o dos párrafos, sin encabezados".to_string()
    } else if length == "detallado" && budget >= 400 {
        "organizado por temas, con un encabezado de nivel 3 (###) por tema y uno o varios párrafos en cada uno. \
         Incluye matices, argumentos y quién propuso o defendió cada cosa"
            .to_string()
    } else {
        "organizado por temas, con un encabezado de nivel 3 (###) por tema y un párrafo en cada uno"
            .to_string()
    };
    format!(
        "Escribe un resumen en prosa de la reunión, de como máximo {budget} palabras, {shape}. \
         La extensión es un límite, no un objetivo: si en la reunión se habló poco, el resumen tiene que ser corto. \
         Cuenta solo lo que se dijo de verdad. No supongas de qué iba la reunión, ni completes con temas, \
         avances, obstáculos o próximos pasos que no aparezcan en la transcripción, ni escribas frases genéricas de relleno. \
         Si apenas hay contenido, dilo tal cual en una o dos frases. \
         No uses viñetas ni listas. Escribe en tercera persona. Responde solo con el resumen en Markdown."
    )
}

const MAP_INSTRUCTION: &str = "Este es un fragmento de una reunión más larga. Extrae notas detalladas en español \
    de este fragmento: temas tratados, datos concretos (cifras, fechas, nombres), opiniones y argumentos de cada parte, \
    decisiones, tareas (con responsable y plazo si se dicen) y dudas abiertas. Usa viñetas. No inventes nada \
    y no hagas introducción ni conclusión.";

fn user_message(context: &str, notes: &str, instruction: &str) -> String {
    let mut s = String::from(context);
    if !notes.trim().is_empty() {
        s.push_str("\n\nNOTAS QUE TOMÓ EL USUARIO DURANTE LA REUNIÓN:\n");
        s.push_str(notes.trim());
    }
    s.push_str("\n\n---\n\n");
    s.push_str(instruction);
    s
}

// ------------------------------------------------------------------ contexto

#[derive(Serialize, Deserialize)]
struct Digest {
    hash: u64,
    text: String,
}

fn hash_of(lines: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    lines.hash(&mut h);
    h.finish()
}

/// Texto base que se pasa al modelo: la transcripción entera si cabe; si no,
/// unas notas por partes (se guardan en caché para no repetirlas al regenerar).
fn context(
    llm: &mut Llm,
    model: &Path,
    dir: &Path,
    lines: &[String],
    system: &str,
    progress: &dyn Fn(&str, f32),
) -> Result<String> {
    let max_chars = max_input_chars(context_tokens(model));
    let chunk_chars = max_chars * 4 / 5;
    let full = lines.join("\n");
    if full.len() <= max_chars {
        return Ok(format!("TRANSCRIPCIÓN DE LA REUNIÓN:\n{full}"));
    }
    let hash = hash_of(lines);
    let cache = dir.join(storage::DIGEST);
    if let Ok(d) = std::fs::read(&cache)
        .ok()
        .map(|b| serde_json::from_slice::<Digest>(&b))
        .transpose()
    {
        if let Some(d) = d.filter(|d| d.hash == hash) {
            return Ok(d.text);
        }
    }

    let mut parts: Vec<String> = chunk_lines(lines, chunk_chars);
    let mut round = 0;
    let text = loop {
        round += 1;
        let total = parts.len();
        let mut notes = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            progress("Leyendo la reunión por partes", i as f32 / total as f32);
            let label = if round == 1 {
                "Fragmento de la transcripción"
            } else {
                "Notas de varias partes"
            };
            let msg = format!(
                "{label} ({} de {total}):\n{part}\n\n---\n\n{MAP_INSTRUCTION}",
                i + 1
            );
            notes.push(format!(
                "### Parte {}\n{}",
                i + 1,
                clean(&llm.chat(model, system, &msg, 1_200)?)
            ));
        }
        let joined = notes.join("\n\n");
        if joined.len() <= max_chars || round >= 3 {
            break joined;
        }
        let note_lines: Vec<String> = joined.lines().map(String::from).collect();
        parts = chunk_lines(&note_lines, chunk_chars);
    };
    let text = format!("NOTAS DETALLADAS DE LA REUNIÓN (sacadas por partes de la transcripción, en orden):\n{text}");
    let _ = std::fs::write(
        &cache,
        serde_json::to_vec(&Digest {
            hash,
            text: text.clone(),
        })?,
    );
    Ok(text)
}

// ------------------------------------------------------------------ generación

/// Por debajo de estas palabras (transcripción + notas) no se llama a la IA.
pub const MIN_WORDS: usize = 40;

/// Texto para grabaciones con muy poca conversación: lo dicho, tal cual.
pub fn too_short(segments: &[Segment], sp: &Speakers, notes: &str) -> String {
    let mut s = String::from(
        "La grabación es demasiado corta para generar un acta o un resumen. Esto es lo que se dijo:\n",
    );
    for seg in segments {
        let who = if seg.speaker == "yo" {
            &sp.yo
        } else {
            &sp.otros
        };
        s.push_str(&format!("\n- **{who}:** {}", seg.text.trim()));
    }
    if segments.is_empty() {
        s.push_str("\n- (nada)");
    }
    if !notes.trim().is_empty() {
        s.push_str(&format!("\n\nTus notas:\n\n{}", notes.trim()));
    }
    s
}

pub struct Request {
    pub acta: bool,
    pub resumen: bool,
}

/// Genera lo pedido y lo guarda en la carpeta de la reunión.
pub fn generate(
    llm: &mut Llm,
    model: &Path,
    meta: &Meta,
    template: &Template,
    req: &Request,
    progress: &dyn Fn(&str, f32),
) -> Result<()> {
    let dir = storage::meeting_dir(&meta.id)?;
    let segments = storage::load_transcript(&meta.id)?;
    let notes = storage::load_notes(&meta.id)?;
    if segments.is_empty() && notes.trim().is_empty() {
        let empty = "No se ha detectado conversación en la grabación.";
        if req.acta {
            storage::save_doc(&meta.id, "acta", empty)?;
        }
        if req.resumen {
            storage::save_doc(&meta.id, "resumen", empty)?;
        }
        return Ok(());
    }
    let system = system_prompt(&meta.speakers);
    let lines = transcript_lines(&segments, &meta.speakers);

    // Con cuatro frases no hay reunión que resumir: el modelo tiende a
    // inventarse una entera. Se deja constancia literal de lo que se dijo.
    if source_words(&lines, &notes) < MIN_WORDS {
        let text = too_short(&segments, &meta.speakers, &notes);
        if req.acta {
            storage::save_doc(&meta.id, "acta", &text)?;
        }
        if req.resumen {
            storage::save_doc(&meta.id, "resumen", &text)?;
        }
        return Ok(());
    }

    progress("Preparando el modelo de IA", 0.0);
    let ctx = context(llm, model, &dir, &lines, &system, progress)?;

    // Acta y resumen comparten el principio del mensaje, así llama-server
    // reutiliza lo ya procesado en la segunda petición.
    if req.acta {
        progress("Generando el acta", 0.0);
        let raw = llm.chat(
            model,
            &system,
            &user_message(&ctx, &notes, &acta_instruction(template)),
            1_800,
        )?;
        storage::save_doc(&meta.id, "acta", &normalize_acta(&raw, template))?;
    }
    if req.resumen {
        progress("Generando el resumen", if req.acta { 0.5 } else { 0.0 });
        let words = source_words(&lines, &notes);
        let max = summary_budget(&meta.summary_length, words) * 2 + 200;
        let raw = llm.chat(
            model,
            &system,
            &user_message(
                &ctx,
                &notes,
                &summary_instruction(&meta.summary_length, words),
            ),
            max,
        )?;
        storage::save_doc(&meta.id, "resumen", &clean(&raw))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::defaults;

    #[test]
    fn chunks_never_split_lines_and_respect_size() {
        let lines: Vec<String> = (0..100)
            .map(|i| format!("[00:00:{i:02}] Yo: frase número {i}"))
            .collect();
        let chunks = chunk_lines(&lines, 300);
        assert!(chunks.len() > 5);
        assert!(chunks.iter().all(|c| c.len() <= 300));
        assert_eq!(chunks.concat().lines().count(), 100);
    }

    #[test]
    fn tiny_recordings_skip_the_model() {
        let sp = Speakers::default();
        let segs = vec![Segment {
            start: 5.0,
            end: 7.0,
            speaker: "yo".into(),
            text: " Gracias a todos. ".into(),
        }];
        let t = too_short(&segs, &sp, "");
        assert!(t.contains("demasiado corta") && t.contains("Gracias a todos."));
        assert!(!t.contains("Tus notas"));
    }

    #[test]
    fn short_meetings_get_short_summaries() {
        assert_eq!(summary_budget("detallado", 30), 18);
        assert_eq!(summary_budget("completo", 5_000), 450);
        assert_eq!(summary_budget("breve", 0), 15);
        let short = summary_instruction("detallado", 30);
        assert!(short.contains("como máximo 18 palabras") && short.contains("sin encabezados"));
        assert!(summary_instruction("detallado", 5_000).contains("###"));
        let lines = vec!["[00:00:01] Yo: hola qué tal".to_string()];
        assert_eq!(source_words(&lines, "una nota"), 5);
    }

    #[test]
    fn cleans_fences_and_think() {
        assert_eq!(
            clean("<think>bla</think>\n```markdown\n## A\nx\n```"),
            "## A\nx"
        );
    }

    #[test]
    fn acta_tasks_become_checkboxes() {
        let t = defaults().into_iter().find(|t| t.id == "generica").unwrap();
        let raw = "Claro, aquí tienes el acta:\n\n## **Resumen**\nTexto.\n\n## Tareas\n- Pedir credenciales — Otros · hoy\n* [X] Revisar el formulario\n\n## Dudas abiertas\n* ¿PDF en la demo?";
        let out = normalize_acta(raw, &t);
        assert!(out.starts_with("## Resumen"));
        assert!(out.contains("- [ ] Pedir credenciales — Otros · hoy"));
        assert!(out.contains("- [x] Revisar el formulario"));
        assert!(out.contains("- ¿PDF en la demo?"));
    }

    #[test]
    fn instruction_lists_template_sections_in_order() {
        let t = defaults().into_iter().find(|t| t.id == "cliente").unwrap();
        let s = acta_instruction(&t);
        let a = s.find("## Necesidades del cliente").unwrap();
        let b = s.find("## Próximos pasos").unwrap();
        assert!(a < b);
        assert!(s.contains("importes"));
    }

    #[test]
    fn transcript_uses_speaker_names() {
        let sp = Speakers {
            yo: "Pablo".into(),
            otros: "Lucía".into(),
        };
        let seg = vec![Segment {
            start: 65.0,
            end: 70.0,
            speaker: "otros".into(),
            text: " Hola ".into(),
        }];
        assert_eq!(transcript_lines(&seg, &sp), vec!["[00:01:05] Lucía: Hola"]);
    }
}

#[cfg(test)]
mod e2e {
    use super::*;
    use crate::templates::defaults;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// Servidor mínimo que imita /v1/chat/completions de llama-server.
    fn fake_server(log: Arc<Mutex<Vec<String>>>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let mut s = stream.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let body = loop {
                    let n = s.read(&mut tmp).unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len: usize = text[..h]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if buf.len() >= h + 4 + len {
                            break String::from_utf8_lossy(&buf[h + 4..h + 4 + len]).to_string();
                        }
                    }
                };
                let req: serde_json::Value = serde_json::from_str(&body).unwrap();
                let user = req["messages"][1]["content"].as_str().unwrap().to_string();
                let answer = if user.contains("Extrae notas detalladas") {
                    "- Se habló del sprint".to_string()
                } else if user.contains("Redacta el acta") {
                    "Claro:\n## Resumen\nTodo bien.\n## Temas tratados\n- Sprint\n## Decisiones\nNinguno.\n## Tareas\n- Hacer X — Yo · lunes\n## Dudas abiertas\nNinguno.".to_string()
                } else {
                    "```markdown\n### Contexto\nUna reunión.\n```".to_string()
                };
                log.lock().unwrap().push(user);
                let resp = serde_json::json!({ "choices": [{ "message": { "content": answer } }] })
                    .to_string();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", resp.len(), resp);
            }
        });
        url
    }

    #[test]
    fn long_meeting_is_chunked_cached_and_saved() {
        let home = std::env::temp_dir().join(format!("minuta-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", home.join("data"));
        let log = Arc::new(Mutex::new(Vec::new()));
        std::env::set_var("MINUTA_LLM_URL", fake_server(log.clone()));

        let meta = storage::create_meeting("Daily largo").unwrap();
        let segs: Vec<Segment> = (0..600)
            .map(|i| Segment {
                start: i as f64 * 5.0,
                end: i as f64 * 5.0 + 4.0,
                speaker: if i % 2 == 0 {
                    "yo".into()
                } else {
                    "otros".into()
                },
                text: format!(
                    "Frase número {i} de la reunión, con algo de contenido para que ocupe espacio."
                ),
            })
            .collect();
        storage::save_transcript(&meta.id, &segs).unwrap();
        storage::save_notes(&meta.id, "Recordar el presupuesto").unwrap();
        let t = defaults().into_iter().find(|t| t.id == "generica").unwrap();
        let mut llm = Llm::default();
        let req = Request {
            acta: true,
            resumen: true,
        };

        generate(
            &mut llm,
            Path::new("modelo.gguf"),
            &meta,
            &t,
            &req,
            &|_, _| {},
        )
        .unwrap();
        let calls = log.lock().unwrap().clone();
        let maps = calls
            .iter()
            .filter(|c| c.contains("Extrae notas detalladas"))
            .count();
        assert!(maps >= 2, "debería trocear la reunión ({maps} partes)");
        assert_eq!(calls.len(), maps + 2);
        assert!(
            calls[maps].contains("NOTAS DETALLADAS")
                && calls[maps].contains("Recordar el presupuesto")
        );

        let acta = storage::load_doc(&meta.id, "acta").unwrap();
        assert!(acta.starts_with("## Resumen"), "{acta}");
        assert!(acta.contains("- [ ] Hacer X — Yo · lunes"));
        assert_eq!(
            storage::load_doc(&meta.id, "resumen").unwrap(),
            "### Contexto\nUna reunión."
        );

        // Regenerar solo el resumen reutiliza las notas por partes.
        generate(
            &mut llm,
            Path::new("modelo.gguf"),
            &meta,
            &t,
            &Request {
                acta: false,
                resumen: true,
            },
            &|_, _| {},
        )
        .unwrap();
        let calls2 = log.lock().unwrap().len();
        assert_eq!(calls2, calls.len() + 1, "no debe repetir las partes");
        std::fs::remove_dir_all(home).ok();
    }
}
