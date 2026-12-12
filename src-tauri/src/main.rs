#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Hábitos: lembra de beber água (meta de garrafas configurável) e empurra para dormir no horário.
//! Todo o estado mora num único state.json na pasta de dados do app.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::Mutex,
    thread,
    time::Duration as StdDuration,
};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, WebviewWindow, WindowEvent,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;
use tauri_plugin_window_state::StateFlags;

const FILE: &str = "state.json";
const WATER_SNOOZE_MIN: i64 = 20;
const SLEEP_SNOOZE_MIN: i64 = 10;
const SLEEP_MAX_SNOOZES: u8 = 2;
const SLEEP_REAPPEAR_MIN: i64 = 5;
const NIGHT_END: (u32, u32) = (5, 0);
const PHRASE: &str = "vou dormir agora";
const TICK_SECS: u64 = 10;
const SERIOUS_TEXT: &str = "Se prepara pra dormir. Não começa mais nenhum jogo nem nada novo.";

// ---------- modelo ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// "HH:MM" — começo da janela da água.
    pub wake_time: String,
    /// "HH:MM" — fim da janela da água.
    pub water_end: String,
    /// "HH:MM" — horário de dormir que se quer alcançar.
    pub sleep_target_final: String,
    /// "HH:MM" — horário de dormir em vigor hoje; anda 15 min a cada 3 dias até o final.
    pub sleep_current_target: String,
    /// "YYYY-MM-DD" do último passo do horário de dormir.
    pub last_step_date: Option<String>,
    /// Garrafas por dia (1–12).
    pub bottles_goal: u32,
    /// Tamanho da garrafa em ml (100–2000).
    pub bottle_ml: u32,
    /// Quanto o horário de dormir anda a cada passo (min).
    pub step_minutes: i64,
    /// A cada quantos dias o horário de dormir anda.
    pub step_every_days: i64,
    /// Começa a avisar tantos minutos antes do horário de dormir.
    pub alerts_start_minutes: i64,
    /// Intervalo entre os avisos leves (min).
    pub alerts_interval_minutes: i64,
    /// Aviso sério (o penúltimo) tantos minutos antes.
    pub serious_alert_minutes: i64,
    pub water_reminders: bool,
    pub sleep_enabled: bool,
    /// Interno: liga o início com o Windows só na primeira execução.
    pub autostart_initialized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            wake_time: "08:00".into(),
            water_end: "22:00".into(),
            sleep_target_final: "00:00".into(),
            sleep_current_target: "01:00".into(),
            last_step_date: None,
            bottles_goal: 7,
            bottle_ml: 500,
            step_minutes: 15,
            step_every_days: 3,
            alerts_start_minutes: 90,
            alerts_interval_minutes: 30,
            serious_alert_minutes: 15,
            water_reminders: true,
            sleep_enabled: true,
            autostart_initialized: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Water {
    date: String,
    /// Horários (RFC 3339) de cada garrafa marcada hoje.
    bottles: Vec<String>,
}

/// Estado da noite em curso. "night" é a data da noite (a da tarde/noite, não a da madrugada).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Night {
    night: String,
    /// Índice do último aviso leve enviado nesta noite.
    last_gentle: Option<i64>,
    serious_sent: bool,
    snoozes_used: u8,
    snooze_until: Option<String>,
    dismissed_at: Option<String>,
}

/// Registro de um dia de água. `goal_ml` é a meta daquele dia, congelada.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DayWater {
    ml: u32,
    goal_ml: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Store {
    settings: Settings,
    water: Water,
    night: Night,
    /// Histórico de água por dia ("YYYY-MM-DD"), guardado para sempre.
    history: BTreeMap<String, DayWater>,
}

/// Coisas que não precisam sobreviver a um reinício.
#[derive(Default)]
struct Runtime {
    water_snooze_until: Option<DateTime<Local>>,
    last_screen: Option<SleepScreen>,
}

struct AppState {
    store: Mutex<Store>,
    rt: Mutex<Runtime>,
}

#[derive(Serialize, Clone, Debug)]
pub struct WaterView {
    date: String,
    count: usize,
    goal: usize,
    bottle_ml: u32,
    total_ml: u32,
    remaining_ml: u32,
    bottles: Vec<String>,
    /// Próximo lembrete previsto (RFC 3339), se houver.
    next_reminder: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SleepScreen {
    /// "idle" | "gentle" | "serious" | "block" | "paused"
    phase: String,
    /// true quando a janela de dormir está na tela.
    blocking: bool,
    snoozes_left: u8,
    phrase: String,
    target: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DayStat {
    date: String,
    ml: u32,
    goal_ml: u32,
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Period {
    ml: u32,
    goal_ml: u32,
    days_hit: u32,
    days: u32,
}

#[derive(Serialize, Clone, Debug)]
pub struct WaterStats {
    week: Period,
    month: Period,
    debt_ml_week: u32,
    debt_ml_month: u32,
    /// Últimos 31 dias, do mais recente para o mais antigo.
    days: Vec<DayStat>,
}

#[derive(Serialize, Clone, Debug)]
pub struct SleepView {
    current_target: String,
    final_target: String,
    /// Horário de dormir desta noite (RFC 3339).
    tonight: String,
    phase: String,
    snoozes_left: u8,
    snooze_until: Option<String>,
    enabled: bool,
}

// ---------- tempo ----------

fn parse_hm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

fn at(date: NaiveDate, t: NaiveTime) -> DateTime<Local> {
    let naive = date.and_time(t);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&naive))
}

fn ts(t: DateTime<Local>) -> String {
    t.to_rfc3339()
}

fn parse_ts(s: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Local))
}

/// Minutos contados a partir do meio-dia, para comparar horários de dormir que cruzam a meia-noite
/// (23:30 = 690, 00:00 = 720, 01:00 = 780).
fn night_minutes(t: NaiveTime) -> i64 {
    use chrono::Timelike;
    let m = (t.hour() * 60 + t.minute()) as i64;
    (m - 12 * 60).rem_euclid(24 * 60)
}

fn from_night_minutes(m: i64) -> NaiveTime {
    let m = (m + 12 * 60).rem_euclid(24 * 60);
    NaiveTime::from_hms_opt((m / 60) as u32, (m % 60) as u32, 0).unwrap()
}

/// Antes do meio-dia ainda conta como a noite anterior.
fn night_of(now: DateTime<Local>) -> NaiveDate {
    use chrono::Timelike;
    let d = now.date_naive();
    if now.hour() < 12 { d.pred_opt().unwrap_or(d) } else { d }
}

fn night_target(night: NaiveDate, t: NaiveTime) -> DateTime<Local> {
    use chrono::Timelike;
    if t.hour() < 12 { at(night.succ_opt().unwrap_or(night), t) } else { at(night, t) }
}

fn night_end(night: NaiveDate) -> DateTime<Local> {
    at(
        night.succ_opt().unwrap_or(night),
        NaiveTime::from_hms_opt(NIGHT_END.0, NIGHT_END.1, 0).unwrap(),
    )
}

// ---------- persistência ----------

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn load_store(app: &AppHandle) -> Store {
    data_dir(app)
        .ok()
        .and_then(|d| fs::read_to_string(d.join(FILE)).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Grava num temporário e troca, para um desligamento no meio não corromper o arquivo.
fn save_store(app: &AppHandle, store: &Store) {
    let Ok(dir) = data_dir(app) else { return };
    let path = dir.join(FILE);
    let tmp = path.with_extension("json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(store) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

// ---------- água ----------

fn goal_ml(s: &Settings) -> u32 {
    s.bottles_goal * s.bottle_ml
}

/// Grava (ou atualiza) o registro do dia em curso no histórico.
fn record_today(store: &mut Store) {
    if store.water.date.is_empty() {
        return;
    }
    let entry = DayWater {
        ml: store.water.bottles.len() as u32 * store.settings.bottle_ml,
        goal_ml: goal_ml(&store.settings),
    };
    store.history.insert(store.water.date.clone(), entry);
}

/// Zera a contagem quando o dia muda, fechando o dia anterior no histórico. Devolve true se zerou.
fn roll_water(store: &mut Store, now: DateTime<Local>) -> bool {
    let today = now.date_naive().to_string();
    if store.water.date != today {
        // Fecha o dia que acabou (se ainda não tinha registro, entra com o que tiver, mesmo 0).
        record_today(store);
        store.water.date = today;
        store.water.bottles.clear();
        record_today(store);
        return true;
    }
    if !store.history.contains_key(&today) {
        record_today(store);
    }
    false
}

fn period(store_hist: &BTreeMap<String, DayWater>, from: NaiveDate, today: NaiveDate, live: &DayWater) -> (Period, u32) {
    let mut p = Period::default();
    let mut d = from;
    while d <= today {
        let rec = if d == today {
            live.clone()
        } else {
            store_hist.get(&d.to_string()).cloned().unwrap_or(DayWater { ml: 0, goal_ml: live.goal_ml })
        };
        p.ml += rec.ml;
        p.goal_ml += rec.goal_ml;
        p.days += 1;
        if rec.goal_ml > 0 && rec.ml >= rec.goal_ml {
            p.days_hit += 1;
        }
        d = d.succ_opt().unwrap();
    }
    let debt = p.goal_ml.saturating_sub(p.ml);
    (p, debt)
}

/// Semana = segunda até hoje; mês = dia 1 até hoje. Dias sem registro contam com a meta atual e 0 ml.
fn water_stats(history: &BTreeMap<String, DayWater>, today: NaiveDate, live: &DayWater) -> WaterStats {
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let first = today.with_day(1).unwrap();
    let (week, debt_ml_week) = period(history, monday, today, live);
    let (month, debt_ml_month) = period(history, first, today, live);
    let days = (0..31)
        .map(|i| {
            let d = today - Duration::days(i);
            let rec = if i == 0 {
                live.clone()
            } else {
                history.get(&d.to_string()).cloned().unwrap_or(DayWater { ml: 0, goal_ml: live.goal_ml })
            };
            DayStat { date: d.to_string(), ml: rec.ml, goal_ml: rec.goal_ml }
        })
        .collect();
    WaterStats { week, month, debt_ml_week, debt_ml_month, days }
}

fn water_interval(s: &Settings) -> Option<(DateTime<Local>, DateTime<Local>, Duration)> {
    let now = Local::now();
    let (w, e) = (parse_hm(&s.wake_time)?, parse_hm(&s.water_end)?);
    let start = at(now.date_naive(), w);
    let end = at(now.date_naive(), e);
    if end <= start {
        return None;
    }
    Some((start, end, (end - start) / s.bottles_goal.max(1) as i32))
}

/// Quando o próximo lembrete deve sair, sem contar o adiamento.
fn water_due(store: &Store) -> Option<DateTime<Local>> {
    if !store.settings.water_reminders || store.water.bottles.len() >= store.settings.bottles_goal as usize {
        return None;
    }
    let (start, end, step) = water_interval(&store.settings)?;
    let last = store
        .water
        .bottles
        .last()
        .and_then(|b| parse_ts(b))
        .filter(|t| *t > start)
        .unwrap_or(start);
    let due = last + step;
    if due > end { None } else { Some(due) }
}

fn water_view(store: &Store, rt: &Runtime) -> WaterView {
    let count = store.water.bottles.len();
    let (goal, ml) = (store.settings.bottles_goal, store.settings.bottle_ml);
    let total = count as u32 * ml;
    let next = water_due(store).map(|d| match rt.water_snooze_until {
        Some(s) if s > d => s,
        _ => d,
    });
    WaterView {
        date: store.water.date.clone(),
        count,
        goal: goal as usize,
        bottle_ml: ml,
        total_ml: total,
        remaining_ml: (goal * ml).saturating_sub(total),
        bottles: store.water.bottles.clone(),
        next_reminder: next.map(ts),
    }
}

fn refresh_tray(app: &AppHandle, count: usize, goal: usize) {
    let label = format!("{count}/{goal}");
    if let Some(tray) = app.tray_by_id("tray") {
        let _ = tray.set_tooltip(Some(format!("Hábitos — água {label}")));
    }
    if let Some(item) = app.try_state::<MenuItem<tauri::Wry>>() {
        let _ = item.set_text(format!("Tomei uma garrafa ({label})"));
    }
}

fn emit_water(app: &AppHandle) {
    let st = app.state::<AppState>();
    let view = {
        let store = st.store.lock().unwrap();
        let rt = st.rt.lock().unwrap();
        water_view(&store, &rt)
    };
    refresh_tray(app, view.count, view.goal);
    let _ = app.emit("water-changed", &view);
}

fn change_water(app: &AppHandle, add: bool) -> WaterView {
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        let now = Local::now();
        roll_water(&mut store, now);
        if add {
            if store.water.bottles.len() < store.settings.bottles_goal as usize * 2 {
                store.water.bottles.push(ts(now));
            }
        } else {
            store.water.bottles.pop();
        }
        record_today(&mut store);
        save_store(app, &store);
        // Marcou: o próximo lembrete recomeça do zero.
        st.rt.lock().unwrap().water_snooze_until = None;
    }
    emit_water(app);
    let store = st.store.lock().unwrap();
    let rt = st.rt.lock().unwrap();
    water_view(&store, &rt)
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}

fn tick_water(app: &AppHandle, now: DateTime<Local>) {
    let st = app.state::<AppState>();
    let mut fire = false;
    let rolled;
    {
        let mut store = st.store.lock().unwrap();
        rolled = roll_water(&mut store, now);
        if rolled {
            save_store(app, &store);
        }
        let mut rt = st.rt.lock().unwrap();
        if let Some(due) = water_due(&store) {
            let snoozed = rt.water_snooze_until.map(|s| now < s).unwrap_or(false);
            if now >= due && !snoozed {
                fire = true;
                rt.water_snooze_until = Some(now + Duration::minutes(WATER_SNOOZE_MIN));
            }
        }
    }
    if rolled {
        emit_water(app);
    }
    if fire {
        let (count, goal) = {
            let s = st.store.lock().unwrap();
            (s.water.bottles.len(), s.settings.bottles_goal)
        };
        notify(app, "Tomou água?", &format!("{count} de {goal} garrafas hoje. Bebe uma e marca aqui."));
        let _ = app.emit("water-reminder", count);
    }
}

// ---------- sono ----------

/// Anda o horário de dormir 15 min em direção à meta a cada 3 dias. Só fora do período da noite.
fn step_sleep(s: &mut Settings, now: DateTime<Local>) -> bool {
    let today = now.date_naive();
    let Some(last) = s.last_step_date.as_deref().and_then(|d| d.parse::<NaiveDate>().ok()) else {
        s.last_step_date = Some(today.to_string());
        return true;
    };
    if (today - last).num_days() < s.step_every_days.max(1) {
        return false;
    }
    let (Some(cur), Some(fin)) = (parse_hm(&s.sleep_current_target), parse_hm(&s.sleep_target_final)) else {
        return false;
    };
    let (c, f) = (night_minutes(cur), night_minutes(fin));
    s.last_step_date = Some(today.to_string());
    if c != f {
        let step = s.step_minutes.max(1);
        let next = if c > f { (c - step).max(f) } else { (c + step).min(f) };
        s.sleep_current_target = from_night_minutes(next).format("%H:%M").to_string();
    }
    true
}

fn sleep_state(store: &Store, now: DateTime<Local>) -> SleepScreen {
    let s = &store.settings;
    let target_t = parse_hm(&s.sleep_current_target).unwrap_or(NaiveTime::from_hms_opt(1, 0, 0).unwrap());
    let night = night_of(now);
    let target = night_target(night, target_t);
    let end = night_end(night);
    let left = SLEEP_MAX_SNOOZES.saturating_sub(if store.night.night == night.to_string() {
        store.night.snoozes_used
    } else {
        0
    });
    let mk = |phase: &str, blocking: bool| SleepScreen {
        phase: phase.into(),
        blocking,
        snoozes_left: left,
        phrase: PHRASE.into(),
        target: s.sleep_current_target.clone(),
    };
    if !s.sleep_enabled || now >= end || now < target - Duration::minutes(s.alerts_start_minutes.max(0)) {
        return mk("idle", false);
    }
    if now < target - Duration::minutes(s.serious_alert_minutes.max(0)) {
        return mk("gentle", false);
    }
    if now < target {
        return mk("serious", false);
    }
    // Passou do horário: bloqueia, a não ser que esteja adiado ou dentro dos 5 min depois do "vou dormir".
    if store.night.night == night.to_string() {
        let snoozed = store.night.snooze_until.as_deref().and_then(parse_ts).map(|u| now < u).unwrap_or(false);
        let dismissed = store
            .night
            .dismissed_at
            .as_deref()
            .and_then(parse_ts)
            .map(|d| now < d + Duration::minutes(SLEEP_REAPPEAR_MIN))
            .unwrap_or(false);
        if snoozed || dismissed {
            return mk("paused", false);
        }
    }
    mk("block", true)
}

/// Garante que o estado da noite é desta noite.
fn roll_night(store: &mut Store, now: DateTime<Local>) {
    let night = night_of(now).to_string();
    if store.night.night != night {
        store.night = Night { night, ..Default::default() };
    }
}

/// Centraliza a janela de dormir no monitor principal.
fn center_on_primary(win: &WebviewWindow) {
    let (Ok(Some(m)), Ok(size)) = (win.primary_monitor(), win.outer_size()) else {
        let _ = win.center();
        return;
    };
    let (mp, ms) = (m.position(), m.size());
    let x = mp.x + (ms.width as i32 - size.width as i32) / 2;
    let y = mp.y + (ms.height as i32 - size.height as i32) / 2;
    let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
}

fn apply_screen(app: &AppHandle, state: &SleepScreen, first: bool) {
    let Some(win) = app.get_webview_window("sleep") else { return };
    if state.blocking {
        if first {
            center_on_primary(&win);
        }
        let _ = win.set_always_on_top(true);
        let _ = win.set_skip_taskbar(true);
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    } else {
        let _ = win.hide();
    }
    let _ = app.emit("sleep-screen", state);
}

#[derive(Debug, PartialEq)]
enum Alert {
    /// Aviso leve, com os minutos que faltam.
    Gentle(i64),
    Serious,
}

fn fmt_minutes(m: i64) -> String {
    match (m / 60, m % 60) {
        (0, mm) => format!("{mm} min"),
        (h, 0) => format!("{h} h"),
        (h, mm) => format!("{h}h{mm:02}"),
    }
}

/// Decide se sai um aviso agora. Cada aviso sai uma vez por noite; se o app abrir no meio,
/// manda só o aviso do intervalo atual, sem rajada.
fn alert_due(store: &mut Store, now: DateTime<Local>, phase: &str) -> Option<Alert> {
    let t = parse_hm(&store.settings.sleep_current_target)?;
    let (start_min, interval) = (store.settings.alerts_start_minutes, store.settings.alerts_interval_minutes.max(5));
    let target = night_target(night_of(now), t);
    match phase {
        "gentle" => {
            let start = target - Duration::minutes(start_min);
            let idx = (now - start).num_minutes() / interval;
            if store.night.last_gentle.map(|l| l >= idx).unwrap_or(false) {
                return None;
            }
            store.night.last_gentle = Some(idx);
            let left = (target - now).num_minutes() + 1;
            Some(Alert::Gentle(left.max(1)))
        }
        "serious" if !store.night.serious_sent => {
            store.night.serious_sent = true;
            Some(Alert::Serious)
        }
        _ => None,
    }
}

fn tick_sleep(app: &AppHandle, now: DateTime<Local>) {
    let st = app.state::<AppState>();
    let (state, warn) = {
        let mut store = st.store.lock().unwrap();
        roll_night(&mut store, now);
        let mut state = sleep_state(&store, now);
        let mut dirty = false;
        if state.phase == "idle" && step_sleep(&mut store.settings, now) {
            dirty = true;
            state = sleep_state(&store, now);
            let _ = app.emit("sleep-changed", sleep_view(&store, now));
        }
        let warn = alert_due(&mut store, now, &state.phase);
        if warn.is_some() {
            dirty = true;
        }
        if dirty {
            save_store(app, &store);
        }
        (state, warn)
    };
    match warn {
        Some(Alert::Gentle(left)) => notify(
            app,
            &format!("Faltam {} pra dormir", fmt_minutes(left)),
            &format!("Hoje é às {}. Vai fechando as coisas.", state.target),
        ),
        Some(Alert::Serious) => notify(app, &format!("Às {} é hora de dormir", state.target), SERIOUS_TEXT),
        None => {}
    }
    let mut rt = st.rt.lock().unwrap();
    let changed = rt.last_screen.as_ref() != Some(&state);
    // No bloqueio, reaplica a cada tique para ficar por cima e com foco se algo passar na frente.
    if changed || state.blocking {
        apply_screen(app, &state, changed);
        rt.last_screen = Some(state);
    }
}

fn sleep_view(store: &Store, now: DateTime<Local>) -> SleepView {
    let state = sleep_state(store, now);
    let t = parse_hm(&store.settings.sleep_current_target).unwrap_or(NaiveTime::from_hms_opt(1, 0, 0).unwrap());
    SleepView {
        current_target: store.settings.sleep_current_target.clone(),
        final_target: store.settings.sleep_target_final.clone(),
        tonight: ts(night_target(night_of(now), t)),
        phase: state.phase,
        snoozes_left: state.snoozes_left,
        snooze_until: store.night.snooze_until.clone(),
        enabled: store.settings.sleep_enabled,
    }
}

/// Força o recálculo imediato da janela de dormir (depois de adiar, dispensar ou mudar ajustes).
fn kick(app: &AppHandle) {
    app.state::<AppState>().rt.lock().unwrap().last_screen = None;
    tick_sleep(app, Local::now());
}

// ---------- comandos ----------

#[tauri::command]
fn get_water(app: AppHandle) -> WaterView {
    let st = app.state::<AppState>();
    let mut store = st.store.lock().unwrap();
    if roll_water(&mut store, Local::now()) {
        save_store(&app, &store);
    }
    let rt = st.rt.lock().unwrap();
    water_view(&store, &rt)
}

#[tauri::command]
fn get_water_stats(app: AppHandle) -> WaterStats {
    let st = app.state::<AppState>();
    let mut store = st.store.lock().unwrap();
    let now = Local::now();
    roll_water(&mut store, now);
    let live = DayWater {
        ml: store.water.bottles.len() as u32 * store.settings.bottle_ml,
        goal_ml: goal_ml(&store.settings),
    };
    water_stats(&store.history, now.date_naive(), &live)
}

#[tauri::command]
fn add_bottle(app: AppHandle) -> WaterView {
    change_water(&app, true)
}

#[tauri::command]
fn remove_bottle(app: AppHandle) -> WaterView {
    change_water(&app, false)
}

#[tauri::command]
fn get_settings(app: AppHandle) -> Settings {
    app.state::<AppState>().store.lock().unwrap().settings.clone()
}

#[tauri::command]
fn set_settings(app: AppHandle, settings: Settings) -> Result<Settings, String> {
    for (name, v) in [
        ("wake_time", &settings.wake_time),
        ("water_end", &settings.water_end),
        ("sleep_target_final", &settings.sleep_target_final),
        ("sleep_current_target", &settings.sleep_current_target),
    ] {
        parse_hm(v).ok_or(format!("{name} precisa ser HH:MM"))?;
    }
    if !(1..=12).contains(&settings.bottles_goal) {
        return Err("bottles_goal tem que ficar entre 1 e 12".into());
    }
    if !(100..=2000).contains(&settings.bottle_ml) {
        return Err("bottle_ml tem que ficar entre 100 e 2000".into());
    }
    if !(1..=120).contains(&settings.step_minutes) {
        return Err("step_minutes tem que ficar entre 1 e 120".into());
    }
    if !(1..=30).contains(&settings.step_every_days) {
        return Err("step_every_days tem que ficar entre 1 e 30".into());
    }
    if !(5..=720).contains(&settings.alerts_start_minutes) {
        return Err("os avisos têm que começar entre 5 min e 12 h antes".into());
    }
    if !(5..=240).contains(&settings.alerts_interval_minutes) {
        return Err("o intervalo dos avisos tem que ficar entre 5 e 240 min".into());
    }
    if settings.serious_alert_minutes < 1 || settings.serious_alert_minutes >= settings.alerts_start_minutes {
        return Err("o aviso sério tem que vir depois do primeiro aviso".into());
    }
    if parse_hm(&settings.water_end) <= parse_hm(&settings.wake_time) {
        return Err("o fim da água tem que ser depois do horário de acordar".into());
    }
    let saved = {
        let st = app.state::<AppState>();
        let mut store = st.store.lock().unwrap();
        let keep_init = store.settings.autostart_initialized;
        let mut s = settings;
        s.autostart_initialized = keep_init;
        if s.last_step_date.is_none() {
            s.last_step_date = store.settings.last_step_date.clone();
        }
        store.settings = s;
        // A meta de hoje acompanha o ajuste; os dias passados ficam como estavam.
        record_today(&mut store);
        save_store(&app, &store);
        st.rt.lock().unwrap().water_snooze_until = None;
        store.settings.clone()
    };
    emit_water(&app);
    kick(&app);
    Ok(saved)
}

#[tauri::command]
fn get_sleep(app: AppHandle) -> SleepView {
    let store = app.state::<AppState>().store.lock().unwrap().clone();
    sleep_view(&store, Local::now())
}

#[tauri::command]
fn get_sleep_screen(app: AppHandle) -> SleepScreen {
    let store = app.state::<AppState>().store.lock().unwrap().clone();
    sleep_state(&store, Local::now())
}

/// Adia 10 min. No máximo 2 vezes por noite, e só depois do horário.
#[tauri::command]
fn snooze_sleep(app: AppHandle) -> Result<SleepView, String> {
    let now = Local::now();
    {
        let st = app.state::<AppState>();
        let mut store = st.store.lock().unwrap();
        roll_night(&mut store, now);
        if sleep_state(&store, now).phase != "block" {
            return Err("não tem nada para adiar agora".into());
        }
        if store.night.snoozes_used >= SLEEP_MAX_SNOOZES {
            return Err("acabaram os adiamentos de hoje".into());
        }
        store.night.snoozes_used += 1;
        store.night.snooze_until = Some(ts(now + Duration::minutes(SLEEP_SNOOZE_MIN)));
        save_store(&app, &store);
    }
    kick(&app);
    Ok(get_sleep(app))
}

/// Tira a janela de dormir por 5 min se a frase estiver certa. Ela volta até as 05:00.
#[tauri::command]
fn dismiss_sleep(app: AppHandle, phrase: String) -> Result<SleepView, String> {
    let norm = phrase.trim().to_lowercase();
    if norm != PHRASE {
        return Err(format!("digite \"{PHRASE}\""));
    }
    let now = Local::now();
    {
        let st = app.state::<AppState>();
        let mut store = st.store.lock().unwrap();
        roll_night(&mut store, now);
        store.night.dismissed_at = Some(ts(now));
        save_store(&app, &store);
    }
    kick(&app);
    Ok(get_sleep(app))
}

/// O atualizador só liga quando há uma chave pública de verdade no tauri.conf.json.
fn updater_enabled(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|p| p.as_str())
        .map(|p| !p.is_empty() && !p.starts_with("TODO"))
        .unwrap_or(false)
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    if !updater_enabled(&app) {
        return Err("atualização automática ainda não configurada".into());
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    Ok(updater.check().await.map_err(|e| e.to_string())?.map(|u| u.version))
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    if !updater_enabled(&app) {
        return Err("atualização automática ainda não configurada".into());
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    if let Some(update) = updater.check().await.map_err(|e| e.to_string())? {
        update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
        app.restart();
    }
    Ok(())
}

#[tauri::command]
fn get_autostart(app: AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    let l = app.autolaunch();
    if enabled { l.enable() } else { l.disable() }.map_err(|e| e.to_string())
}

#[tauri::command]
fn hide_window(window: WebviewWindow) -> Result<(), String> {
    window.hide().map_err(|e| e.to_string())
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

// ---------- janela e bandeja ----------

fn keep_on_screen(window: &WebviewWindow) {
    let (Ok(Some(monitor)), Ok(pos), Ok(size)) =
        (window.current_monitor(), window.outer_position(), window.outer_size())
    else {
        return;
    };
    let area = monitor.work_area();
    let (ax, ay) = (area.position.x, area.position.y);
    let (aw, ah) = (area.size.width as i32, area.size.height as i32);
    let (w, h) = (size.width as i32, size.height as i32);
    let x = pos.x.clamp(ax, (ax + aw - w).max(ax));
    let y = pos.y.clamp(ay, (ay + ah - h).max(ay));
    if (x, y) != (pos.x, pos.y) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        keep_on_screen(&w);
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn toggle(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let visible = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false);
        if visible && w.is_focused().unwrap_or(false) {
            let _ = w.hide();
        } else {
            show(app);
        }
    }
}

/// Log simples em %LOCALAPPDATA%\com.pedronly.habitos\habitos.log, para diagnosticar quando o app não sobe.
fn log_line(msg: &str) {
    use std::io::Write;
    let base = std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let dir = base.join("com.pedronly.habitos");
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(dir.join("habitos.log")) {
        let _ = writeln!(f, "{} {}", Local::now().format("%Y-%m-%d %H:%M:%S"), msg);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| log_line(&format!("PANIC: {info}"))));
    log_line(&format!("inicio v{}", env!("CARGO_PKG_VERSION")));
    let result = tauri::Builder::default()
        // Estado registrado antes das janelas: a tela pode chamar comandos antes do setup terminar.
        .manage(AppState { store: Mutex::new(Store::default()), rt: Mutex::new(Runtime::default()) })
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(StateFlags::POSITION)
                .with_denylist(&["sleep"])
                .build(),
        )
        .setup(|app| {
            log_line("setup: comecou");
            let handle = app.handle().clone();
            let mut store = load_store(&handle);
            roll_water(&mut store, Local::now());
            let first_run = !store.settings.autostart_initialized;
            if !store.settings.autostart_initialized {
                let _ = handle.autolaunch().enable();
                store.settings.autostart_initialized = true;
            }
            save_store(&handle, &store);
            let count = store.water.bottles.len();
            let goal = store.settings.bottles_goal;
            *app.state::<AppState>().store.lock().unwrap() = store;
            emit_water(app.handle());
            let _ = app.emit("sleep-changed", ());

            if let Some(w) = app.get_webview_window("main") {
                keep_on_screen(&w);
            }

            let drink = MenuItem::with_id(app, "drink", format!("Tomei uma garrafa ({count}/{goal})"), true, None::<&str>)?;
            let open = MenuItem::with_id(app, "show", "Abrir", true, None::<&str>)?;
            let update = MenuItem::with_id(app, "update", "Verificar atualizações", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let exit = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let menu = if updater_enabled(&handle) {
                Menu::with_items(app, &[&drink, &open, &update, &sep, &exit])?
            } else {
                Menu::with_items(app, &[&drink, &open, &sep, &exit])?
            };
            app.manage(drink.clone());
            TrayIconBuilder::with_id("tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip(format!("Hábitos — água {count}/{goal}"))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "drink" => {
                        change_water(app, true);
                    }
                    "show" => show(app),
                    "update" => {
                        show(app);
                        let _ = app.emit("check-update", ());
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        toggle(tray.app_handle());
                    }
                })
                .build(app)?;

            // Relógio de fundo: água e sono, a cada 10 s.
            thread::spawn(move || loop {
                let now = Local::now();
                tick_water(&handle, now);
                tick_sleep(&handle, now);
                thread::sleep(StdDuration::from_secs(TICK_SECS));
            });
            if first_run {
                show(app.handle());
            }
            log_line("setup: terminou");
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // O X / Alt+F4 escondem a janela principal; a de dormir não fecha assim.
                api.prevent_close();
                if window.label() == "main" {
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_water,
            get_water_stats,
            add_bottle,
            remove_bottle,
            get_settings,
            set_settings,
            get_sleep,
            get_sleep_screen,
            snooze_sleep,
            dismiss_sleep,
            check_update,
            install_update,
            get_autostart,
            set_autostart,
            hide_window,
            quit
        ])
        .run(tauri::generate_context!());
    if let Err(e) = result {
        log_line(&format!("ERRO ao iniciar: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn night_math() {
        assert_eq!(night_minutes(t(0, 0)), 720);
        assert_eq!(night_minutes(t(23, 30)), 690);
        assert_eq!(from_night_minutes(780), t(1, 0));
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        // 01:00 da madrugada de 13/12 ainda é a noite de 12/12.
        assert_eq!(night_of(at(d.succ_opt().unwrap(), t(1, 0))), d);
        assert_eq!(night_target(d, t(0, 0)).date_naive(), d.succ_opt().unwrap());
        assert_eq!(night_target(d, t(23, 0)).date_naive(), d);
    }

    #[test]
    fn step_goes_toward_final() {
        let mut s = Settings { last_step_date: Some("2026-12-01".into()), ..Default::default() };
        let now = at(NaiveDate::from_ymd_opt(2026, 12, 12).unwrap(), t(15, 0));
        assert!(step_sleep(&mut s, now));
        assert_eq!(s.sleep_current_target, "00:45");
        assert!(!step_sleep(&mut s, now));
        s.step_minutes = 30;
        s.step_every_days = 1;
        s.last_step_date = Some("2026-12-11".into());
        assert!(step_sleep(&mut s, now));
        assert_eq!(s.sleep_current_target, "00:15");
        s.sleep_current_target = "00:00".into();
        s.last_step_date = Some("2026-12-01".into());
        step_sleep(&mut s, now);
        assert_eq!(s.sleep_current_target, "00:00");
    }

    #[test]
    fn phases() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let mut store = Store::default(); // meta 01:00
        let p = |store: &Store, dd: NaiveDate, h, m| sleep_state(store, at(dd, t(h, m))).phase;
        let next = d.succ_opt().unwrap();
        // meta 01:00, avisos a partir de 90 min antes (23:30), aviso sério 15 min antes (00:45).
        assert_eq!(p(&store, d, 23, 0), "idle");
        assert_eq!(p(&store, d, 23, 40), "gentle");
        assert_eq!(p(&store, next, 0, 40), "gentle");
        assert_eq!(p(&store, next, 0, 50), "serious");
        assert_eq!(p(&store, next, 1, 5), "block");
        assert_eq!(p(&store, next, 5, 1), "idle");
        store.night = Night {
            night: d.to_string(),
            dismissed_at: Some(ts(at(next, t(1, 5)))),
            ..Default::default()
        };
        assert_eq!(p(&store, next, 1, 8), "paused");
        assert_eq!(p(&store, next, 1, 11), "block");
    }

    #[test]
    fn water_uses_settings() {
        let mut store = Store::default();
        store.settings.bottles_goal = 4;
        store.settings.bottle_ml = 750;
        store.water.bottles = vec![ts(Local::now())];
        let v = water_view(&store, &Runtime::default());
        assert_eq!((v.goal, v.bottle_ml, v.total_ml, v.remaining_ml), (4, 750, 750, 2250));
    }

    #[test]
    fn alerts_fire_once_per_slot() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let next = d.succ_opt().unwrap();
        let mut store = Store::default(); // 01:00, começa 23:30, a cada 30, sério 00:45
        let at_ = |store: &mut Store, dd: NaiveDate, h, m| {
            let now = at(dd, t(h, m));
            let ph = sleep_state(store, now).phase;
            alert_due(store, now, &ph)
        };
        assert_eq!(at_(&mut store, d, 23, 0), None);
        assert_eq!(at_(&mut store, d, 23, 30), Some(Alert::Gentle(91)));
        assert_eq!(at_(&mut store, d, 23, 40), None);
        assert_eq!(at_(&mut store, next, 0, 0), Some(Alert::Gentle(61)));
        assert_eq!(at_(&mut store, next, 0, 30), Some(Alert::Gentle(31)));
        assert_eq!(at_(&mut store, next, 0, 44), None);
        assert_eq!(at_(&mut store, next, 0, 45), Some(Alert::Serious));
        assert_eq!(at_(&mut store, next, 0, 50), None);
        // Abrindo o app no meio da janela: só o aviso do intervalo atual.
        let mut fresh = Store::default();
        assert_eq!(at_(&mut fresh, next, 0, 20), Some(Alert::Gentle(41)));
        assert_eq!(at_(&mut fresh, next, 0, 25), None);
    }

    #[test]
    fn custom_target_before_midnight() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let mut store = Store::default();
        store.settings.sleep_current_target = "22:30".into();
        store.settings.alerts_start_minutes = 60;
        let p = |store: &Store, h, m| sleep_state(store, at(d, t(h, m))).phase;
        assert_eq!(p(&store, 21, 20), "idle");
        assert_eq!(p(&store, 21, 30), "gentle");
        assert_eq!(p(&store, 22, 20), "serious");
        assert_eq!(p(&store, 22, 31), "block");
    }

    fn hist(entries: &[(&str, u32, u32)]) -> BTreeMap<String, DayWater> {
        entries.iter().map(|(d, ml, g)| (d.to_string(), DayWater { ml: *ml, goal_ml: *g })).collect()
    }

    #[test]
    fn stats_week_and_month() {
        // 2026-12-02 é quarta. Semana = seg 30/11 .. qua 02/12; mês = 01/12 .. 02/12.
        let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let h = hist(&[("2026-11-30", 3500, 3500), ("2026-12-01", 2000, 3000)]);
        let live = DayWater { ml: 1000, goal_ml: 3500 };
        let st = water_stats(&h, today, &live);
        assert_eq!(st.week, Period { ml: 6500, goal_ml: 10000, days_hit: 1, days: 3 });
        assert_eq!(st.debt_ml_week, 3500);
        assert_eq!(st.month, Period { ml: 3000, goal_ml: 6500, days_hit: 0, days: 2 });
        assert_eq!(st.debt_ml_month, 3500);
        assert_eq!(st.days.len(), 31);
        assert_eq!(st.days[0], DayStat { date: "2026-12-02".into(), ml: 1000, goal_ml: 3500 });
        assert_eq!(st.days[2].date, "2026-11-30");
    }

    #[test]
    fn stats_missing_days_are_debt() {
        // Segunda dia 7; app desligado no domingo e no sábado não aparece na semana.
        let today = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(); // quarta
        let h = hist(&[("2026-12-07", 3500, 3500)]); // terça 08 sem registro
        let live = DayWater { ml: 3500, goal_ml: 3500 };
        let st = water_stats(&h, today, &live);
        assert_eq!(st.week, Period { ml: 7000, goal_ml: 10500, days_hit: 2, days: 3 });
        assert_eq!(st.debt_ml_week, 3500);
        // Mês: 1..9 = 9 dias, só 07 e 09 com água.
        assert_eq!(st.month.days, 9);
        assert_eq!(st.month.goal_ml, 9 * 3500);
        assert_eq!(st.debt_ml_month, 7 * 3500);
        // Segunda-feira: semana de 1 dia.
        let mon = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let st = water_stats(&h, mon, &DayWater { ml: 500, goal_ml: 3500 });
        assert_eq!(st.week.days, 1);
        assert_eq!(st.debt_ml_week, 3000);
        // Mais água que a meta não gera dívida negativa.
        let st = water_stats(&BTreeMap::new(), mon, &DayWater { ml: 5000, goal_ml: 3500 });
        assert_eq!(st.debt_ml_week, 0);
    }

    #[test]
    fn history_survives_rollover_and_freezes_goal() {
        let mut store = Store::default();
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        roll_water(&mut store, at(d1, t(9, 0)));
        store.water.bottles = vec!["x".into(), "y".into()];
        record_today(&mut store);
        assert_eq!(store.history["2026-12-12"], DayWater { ml: 1000, goal_ml: 3500 });
        // Dia seguinte, com meta nova: o dia 12 continua com a meta antiga.
        let d2 = d1.succ_opt().unwrap();
        assert!(roll_water(&mut store, at(d2, t(0, 1))));
        store.settings.bottles_goal = 8;
        record_today(&mut store);
        assert_eq!(store.history["2026-12-12"], DayWater { ml: 1000, goal_ml: 3500 });
        assert_eq!(store.history["2026-12-13"], DayWater { ml: 0, goal_ml: 4000 });
        assert!(store.water.bottles.is_empty());
    }
}
