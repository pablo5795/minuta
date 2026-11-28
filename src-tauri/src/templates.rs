//! Plantillas del acta. El resumen no usa plantillas.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SectionKind {
    /// Párrafo de texto
    Text,
    /// Lista con viñetas
    List,
    /// Lista de tareas con casillas
    Tasks,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Section {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub kind: SectionKind,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Template {
    pub id: String,
    pub name: String,
    /// Si el título de la reunión contiene alguna, se elige esta plantilla.
    #[serde(default)]
    pub keywords: Vec<String>,
    pub sections: Vec<Section>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub is_default: bool,
}

fn s(name: &str, description: &str, kind: SectionKind) -> Section {
    Section {
        name: name.into(),
        description: description.into(),
        kind,
    }
}

fn t(
    id: &str,
    name: &str,
    keywords: &[&str],
    sections: Vec<Section>,
    instructions: &str,
    is_default: bool,
) -> Template {
    Template {
        id: id.into(),
        name: name.into(),
        keywords: keywords.iter().map(|k| k.to_string()).collect(),
        sections,
        instructions: instructions.into(),
        is_default,
    }
}

pub fn defaults() -> Vec<Template> {
    use SectionKind::*;
    vec![
        t(
            "generica",
            "Genérica",
            &[],
            vec![
                s("Resumen", "3-6 frases sobre lo que se habló", Text),
                s("Temas tratados", "Los asuntos principales", List),
                s("Decisiones", "Acuerdos cerrados", List),
                s("Tareas", "Quién hace qué y para cuándo", Tasks),
                s("Dudas abiertas", "Lo que quedó sin resolver", List),
            ],
            "",
            true,
        ),
        t(
            "daily",
            "Daily",
            &[
                "daily",
                "dailies",
                "stand-up",
                "standup",
                "seguimiento diario",
            ],
            vec![
                s("Resumen", "2-3 frases", Text),
                s(
                    "Avances",
                    "Lo que se ha terminado o avanzado, por persona si se sabe",
                    List,
                ),
                s("Bloqueos", "Lo que impide avanzar", List),
                s("Tareas", "Quién hace qué y para cuándo", Tasks),
            ],
            "Sé breve y concreto.",
            false,
        ),
        t(
            "cliente",
            "Reunión con cliente",
            &["cliente", "presupuesto", "demo", "propuesta"],
            vec![
                s("Resumen", "3-6 frases", Text),
                s("Necesidades del cliente", "Qué pide y por qué", List),
                s("Compromisos", "Lo que hemos prometido, con plazos", List),
                s("Decisiones", "Acuerdos cerrados", List),
                s("Tareas", "Quién hace qué y para cuándo", Tasks),
                s("Próximos pasos", "Siguiente reunión o entrega", List),
            ],
            "Tono formal. Si se mencionan importes, fechas o plazos, cópialos tal cual.",
            false,
        ),
        t(
            "entrevista",
            "Entrevista",
            &["entrevista", "candidato", "candidata", "selección"],
            vec![
                s("Resumen", "Perfil y valoración general en 3-5 frases", Text),
                s("Puntos fuertes", "", List),
                s("Puntos a mejorar", "", List),
                s(
                    "Respuestas destacadas",
                    "Preguntas importantes y lo que respondió",
                    List,
                ),
                s("Siguientes pasos", "", Tasks),
            ],
            "Sé objetivo y no valores aspectos personales que no tengan que ver con el puesto.",
            false,
        ),
        t(
            "retro",
            "Retrospectiva",
            &["retro", "retrospectiva"],
            vec![
                s("Qué fue bien", "", List),
                s("Qué mejorar", "", List),
                s("Acciones", "Mejoras acordadas, con responsable", Tasks),
            ],
            "",
            false,
        ),
    ]
}

fn path() -> PathBuf {
    crate::storage::app_data_dir().join("plantillas.json")
}

pub fn load() -> Vec<Template> {
    std::fs::read(path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Template>>(&b).ok())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(defaults)
}

fn save_all(list: &[Template]) -> Result<()> {
    std::fs::create_dir_all(crate::storage::app_data_dir())?;
    std::fs::write(path(), serde_json::to_vec_pretty(list)?)?;
    Ok(())
}

pub fn validate(t: &Template) -> Result<()> {
    if t.name.trim().is_empty() {
        bail!("La plantilla necesita un nombre");
    }
    if t.sections.is_empty() {
        bail!("La plantilla necesita al menos una sección");
    }
    if t.sections.iter().any(|s| s.name.trim().is_empty()) {
        bail!("Todas las secciones necesitan un nombre");
    }
    Ok(())
}

/// Guarda (crea o actualiza) una plantilla. Si se marca como predeterminada,
/// las demás dejan de serlo.
pub fn upsert(mut t: Template) -> Result<Template> {
    validate(&t)?;
    t.name = t.name.trim().to_string();
    t.keywords = t
        .keywords
        .iter()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .collect();
    let mut list = load();
    if t.id.is_empty() {
        t.id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    }
    if t.is_default {
        for other in list.iter_mut() {
            other.is_default = false;
        }
    }
    match list.iter_mut().find(|x| x.id == t.id) {
        Some(existing) => *existing = t.clone(),
        None => list.push(t.clone()),
    }
    if !list.iter().any(|x| x.is_default) {
        list[0].is_default = true;
    }
    save_all(&list)?;
    Ok(list.into_iter().find(|x| x.id == t.id).unwrap())
}

pub fn delete(id: &str) -> Result<()> {
    let mut list = load();
    if list.len() <= 1 {
        bail!("Tiene que quedar al menos una plantilla");
    }
    let before = list.len();
    list.retain(|t| t.id != id);
    if list.len() == before {
        return Err(anyhow!("No existe la plantilla"));
    }
    if !list.iter().any(|x| x.is_default) {
        list[0].is_default = true;
    }
    save_all(&list)
}

pub fn find(id: &str) -> Option<Template> {
    load().into_iter().find(|t| t.id == id)
}

pub fn default_template() -> Template {
    let list = load();
    list.iter()
        .find(|t| t.is_default)
        .cloned()
        .unwrap_or_else(|| list[0].clone())
}

/// La plantilla cuya palabra clave aparece en el título; si no, la predeterminada.
pub fn for_title(title: &str) -> Template {
    let list = load();
    pick_for_title(&list, title).unwrap_or_else(default_template)
}

pub fn pick_for_title(list: &[Template], title: &str) -> Option<Template> {
    let title = crate::storage::normalize(title);
    list.iter()
        .find(|t| {
            t.keywords.iter().any(|k| {
                let k = crate::storage::normalize(k);
                !k.is_empty() && title.contains(&k)
            })
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_one_is_default() {
        let d = defaults();
        assert!(d.iter().all(|t| validate(t).is_ok()));
        assert_eq!(d.iter().filter(|t| t.is_default).count(), 1);
    }

    #[test]
    fn picks_template_by_keyword_ignoring_accents() {
        let d = defaults();
        assert_eq!(pick_for_title(&d, "Daily equipo DMS").unwrap().id, "daily");
        assert_eq!(
            pick_for_title(&d, "Revisión con CLIENTE Talleres")
                .unwrap()
                .id,
            "cliente"
        );
        assert_eq!(
            pick_for_title(&d, "Entrevista candidata frontend")
                .unwrap()
                .id,
            "entrevista"
        );
        assert!(pick_for_title(&d, "Planificación del sprint").is_none());
    }
}
