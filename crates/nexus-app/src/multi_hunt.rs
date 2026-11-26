//! Bonus hunt multi-espèces : plusieurs espèces cochées, une seule recherche, un résultat par système.
//!
//! Les calculs d'origine ne sont pas touchés : chaque espèce cochée passe par `untouched::find`
//! (mêmes requêtes Spansh, mêmes probabilités `chance`, même valeur ×5 `value_first_logged`, mêmes
//! exclusions : échantillonnée, cartographiée sans le genre, système peuplé, footfall). Les recherches
//! partent en parallèle, puis les résultats sont fusionnés par système, sans doublon.

use crate::jobs::Slot;
use crate::pages::navigation::PlannedRoute;
use crate::tours;
use crate::untouched::{self, Candidate, Evidence, Stats};
use crate::widgets::{self, footnote, short_credits};
use egui::{RichText, Ui};
use egui_phosphor::regular as icon;
use nexus_data::exobio::{self, Species};
use nexus_model::GameState;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

/// Une espèce trouvée sur une planète d'un système.
#[derive(Debug, Clone)]
pub struct Hit {
    pub species: &'static str,
    pub candidate: Candidate,
}

/// Un système (une seule ligne), avec toutes les espèces cochées qui y sont probables.
#[derive(Debug, Clone)]
pub struct SystemHit {
    pub system: String,
    pub distance_ly: f64,
    pub hits: Vec<Hit>,
}

impl SystemHit {
    /// Valeur attendue (somme chance × valeur ×5) des espèces gardées par les filtres.
    fn expected(&self, f: &Filters) -> f64 {
        self.hits.iter().filter(|h| f.keep(&h.candidate)).map(|h| f64::from(h.candidate.chance) * h.candidate.value_first_logged as f64).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Filters {
    no_record: bool,
    mapped: bool,
    min_chance: f32,
    /// Distance maximale à l'étoile d'arrivée, ls (0 = toutes), comme le filtre d'origine.
    max_ls: u32,
    /// Gravité maximale, g (0 = toutes), comme le filtre d'origine.
    max_g: f32,
}

impl Filters {
    /// Même règle que `Filters::keep` d'exobio.rs.
    fn keep(&self, c: &Candidate) -> bool {
        let ev = match c.evidence {
            Evidence::NoTrace => self.no_record,
            Evidence::GenusConfirmed => self.mapped,
        };
        ev && c.chance >= self.min_chance
            && (self.max_ls == 0 || c.distance_ls.is_none_or(|d| d <= f64::from(self.max_ls)))
            && (self.max_g <= 0.0 || c.gravity_g.is_none_or(|g| g <= f64::from(self.max_g)))
    }
}

/// Ce que le panneau demande à la page Exobiology (mêmes actions que l'original).
pub enum HuntAction {
    /// « Tour the best N » : un itinéraire vers la page Navigation.
    Follow(PlannedRoute),
    /// Tracer une route vers un système.
    PlotTo(String),
}

/// Systèmes dans un itinéraire (même nombre que l'original : TOUR_PLANETS = 15).
const TOUR_SYSTEMS: usize = 15;

/// Itinéraire à travers les meilleurs systèmes, une étape par système, avec toutes ses espèces.
fn tour(gs: &GameState, list: &[&SystemHit], f: &Filters) -> PlannedRoute {
    let mut total: i64 = 0;
    let stops = list
        .iter()
        .map(|s| {
            let kept: Vec<&Hit> = s.hits.iter().filter(|h| f.keep(&h.candidate)).collect();
            total += kept.iter().map(|h| h.candidate.value_first_logged).sum::<i64>();
            let note = kept.iter().map(|h| format!("{} {:.0}% ({})", h.species, h.candidate.chance * 100.0, h.candidate.body)).collect::<Vec<_>>().join(" · ");
            tours::Stop { system: s.system.clone(), pos: kept.first().and_then(|h| h.candidate.system_pos), note, value: kept.iter().map(|h| h.candidate.value_first_logged as u64).sum() }
        })
        .collect();
    let summary = format!("{} systèmes · plusieurs espèces · jusqu'à {} si premier", list.len(), short_credits(total));
    tours::tour_through("Bonus hunt", summary, gs.location.star_pos, tours::jump_range(gs), stops)
}

type Outcome = Result<(Vec<SystemHit>, Vec<(&'static str, Stats)>), String>;

struct State {
    checked: BTreeSet<&'static str>,
    radius: u32,
    filters: Filters,
    shown: usize,
    job: Slot<Outcome>,
}

const ROWS: usize = 25;

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        let mut checked = BTreeSet::new();
        checked.insert("Stratum Tectonicas");
        Mutex::new(State {
            checked,
            radius: 500,
            filters: Filters { no_record: true, mapped: false, min_chance: 0.0, max_ls: 0, max_g: 0.0 },
            shown: ROWS,
            job: Slot::default(),
        })
    })
}

/// Toutes les espèces (toutes familles, sans les échantillons thargoïdes), les plus chères en premier.
fn all_targets() -> Vec<&'static Species> {
    let mut v: Vec<&'static Species> = exobio::all_species().iter().filter(|s| !s.thargoid).collect();
    v.sort_by(|a, b| a.genus.cmp(b.genus).then(b.value.cmp(&a.value)).then(a.name.cmp(b.name)));
    v
}

/// Regroupe par système ; la même espèce sur deux planètes d'un système garde les deux planètes.
fn merge(per_species: Vec<(&'static str, Vec<Candidate>)>) -> Vec<SystemHit> {
    let mut by_sys: BTreeMap<String, SystemHit> = BTreeMap::new();
    for (sp, list) in per_species {
        for c in list {
            let e = by_sys.entry(c.system.clone()).or_insert_with(|| SystemHit { system: c.system.clone(), distance_ly: c.distance_ly, hits: Vec::new() });
            e.distance_ly = e.distance_ly.min(c.distance_ly);
            e.hits.push(Hit { species: sp, candidate: c });
        }
    }
    let mut out: Vec<SystemHit> = by_sys.into_values().collect();
    for s in &mut out {
        s.hits.sort_by(|a, b| b.candidate.chance.total_cmp(&a.candidate.chance).then(a.candidate.body.cmp(&b.candidate.body)));
    }
    out
}

/// Le panneau qui remplace le Bonus hunt d'origine.
pub fn panel(ui: &mut Ui, gs: &GameState, spansh: &nexus_spansh::Spansh, rt: &tokio::runtime::Handle, db: Option<&nexus_galaxy::GalaxyDb>) -> Option<HuntAction> {
    let mut action = None;
    let mut guard = state().lock().unwrap_or_else(|p| p.into_inner());
    let st = &mut *guard;
    if st.job.tick() {
        st.shown = ROWS;
    }
    let targets = all_targets();

    // --- Choix des espèces ---
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Espèces cochées : {}", st.checked.len())).strong());
        if widgets::button(ui, "Tout sélectionner").clicked() {
            st.checked = targets.iter().map(|s| s.name).collect();
        }
        if widgets::button(ui, "Tout désélectionner").clicked() {
            st.checked.clear();
        }
    });
    egui::ScrollArea::vertical().id_salt("multi-species").max_height(220.0).show(ui, |ui| {
        let mut genus = "";
        for s in &targets {
            if s.genus != genus {
                genus = s.genus;
                ui.add_space(4.0);
                ui.label(RichText::new(genus).strong());
            }
            let mut on = st.checked.contains(s.name);
            let text = format!("{} · {} si premier", s.name, short_credits(nexus_data::bio_predict::payout(s.value, true)));
            if ui.checkbox(&mut on, text).changed() {
                if on {
                    st.checked.insert(s.name);
                } else {
                    st.checked.remove(s.name);
                }
            }
        }
    });
    ui.add_space(6.0);

    // --- Rayon + recherche ---
    ui.horizontal(|ui| {
        widgets::segmented(ui, &mut st.radius, &[(250, "250 ly"), (500, "500 ly"), (1000, "1,000 ly"), (2000, "2,000 ly")]);
        let busy = st.job.busy();
        let label = if busy { format!("{} Searching…", icon::HOURGLASS) } else { format!("{} Search", icon::MAGNIFYING_GLASS) };
        let clicked = ui.add_enabled_ui(!busy && !st.checked.is_empty(), |ui| widgets::primary_button(ui, &label)).inner.clicked();
        if busy {
            ui.spinner();
        }
        if clicked {
            let species: Vec<&'static Species> = targets.iter().copied().filter(|s| st.checked.contains(s.name)).collect();
            let radius = f64::from(st.radius);
            let sp = spansh.clone();
            let db = db.cloned();
            // `star_pos` est optionnel : sans position connue, on ne peut pas chercher, on le dit.
            let Some(origin) = gs.location.star_pos else {
                st.job.last = Some(Err("Position du vaisseau inconnue : connectez le journal du jeu, puis réessayez.".to_string()));
                return action;
            };
            st.job.run_async(ui.ctx(), rt, async move {
                let mut set = tokio::task::JoinSet::new();
                for s in species {
                    let sp = sp.clone();
                    let db = db.clone();
                    set.spawn(async move {
                        let q = untouched::Query { species: s, origin, radius_ly: radius, limit: 200 };
                        let ff = move |name: &str| db.as_ref().and_then(|d| d.body_by_name(name).ok().flatten()).is_some_and(|b| b.was_footfalled.is_some_and(|f| f.value));
                        untouched::find(&sp, &q, ff).await.map(|(l, st)| (s.name, l, st))
                    });
                }
                let mut lists = Vec::new();
                let mut stats = Vec::new();
                while let Some(r) = set.join_next().await {
                    let (name, l, s) = r.map_err(|e| e.to_string())??;
                    lists.push((name, l));
                    stats.push((name, s));
                }
                stats.sort_by(|a, b| a.0.cmp(b.0));
                Ok((merge(lists), stats))
            });
        }
    });
    ui.add_space(6.0);

    // --- Résultats ---
    match &st.job.last {
        None if !st.job.busy() => footnote(ui, "Cochez une ou plusieurs espèces et un rayon, puis Search. Chaque système n'apparaît qu'une fois, avec toutes les espèces probables."),
        None => {}
        Some(Err(e)) => {
            ui.label(RichText::new(format!("{} {e}", icon::WARNING_CIRCLE)).color(crate::theme::pal::BAD));
        }
        Some(Ok((systems, stats))) => {
            for (name, s) in stats {
                footnote(ui, &format!("{name} : {} planètes examinées, {} déjà échantillonnées, {} cartographiées sans le genre, {} en système peuplé, {} avec footfall.", s.examined, s.sampled, s.mapped_without, s.populated, s.footfalled));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut st.filters.no_record, "No record");
                ui.checkbox(&mut st.filters.mapped, "Mapped, no samples");
                let mut pct = st.filters.min_chance * 100.0;
                if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix(" % min")).changed() {
                    st.filters.min_chance = pct / 100.0;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Max ls (0 = tous)");
                ui.add(egui::DragValue::new(&mut st.filters.max_ls).range(0..=1_000_000).speed(100.0).suffix(" ls"));
                ui.label("Gravité max (0 = toutes)");
                ui.add(egui::DragValue::new(&mut st.filters.max_g).range(0.0..=10.0).speed(0.05).suffix(" g"));
            });
            let f = st.filters;
            let mut shown: Vec<&SystemHit> = systems.iter().filter(|s| s.hits.iter().any(|h| f.keep(&h.candidate))).collect();
            shown.sort_by(|a, b| b.expected(&f).total_cmp(&a.expected(&f)).then(a.distance_ly.total_cmp(&b.distance_ly)));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("{} systèmes", shown.len())).strong());
                let n = shown.len().min(TOUR_SYSTEMS);
                if n > 0
                    && widgets::primary_button(ui, &format!("{} Tour the best {n}", icon::PATH))
                        .on_hover_text("Un itinéraire à travers les meilleurs systèmes, le plus proche d'abord, sur la page Navigation")
                        .clicked()
                {
                    action = Some(HuntAction::Follow(tour(gs, &shown[..n], &f)));
                }
            });
            for s in shown.iter().take(st.shown) {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&s.system).strong());
                    ui.label(format!("{:.0} ly · jusqu'à {} attendus", s.distance_ly, short_credits(s.expected(&f) as i64)));
                    if ui.small_button(icon::COPY).on_hover_text("Copier le nom du système").clicked() {
                        ui.ctx().copy_text(s.system.clone());
                    }
                    if ui.small_button(icon::PATH).on_hover_text("Plot a route there").clicked() {
                        action = Some(HuntAction::PlotTo(s.system.clone()));
                    }
                });
                for h in s.hits.iter().filter(|h| f.keep(&h.candidate)) {
                    let c = &h.candidate;
                    let ls = c.distance_ls.map_or(String::new(), |d| format!(" · {d:.0} ls"));
                    ui.label(format!("   {:>3.0} %  {}  — {}{} · {} si premier · {}", c.chance * 100.0, h.species, c.body, ls, short_credits(c.value_first_logged), c.evidence.label()));
                }
            }
            if shown.len() > st.shown && widgets::button(ui, &format!("Show {} more", (shown.len() - st.shown).min(ROWS))).clicked() {
                st.shown += ROWS;
            }
        }
    }
    action
}
