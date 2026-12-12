#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Hábito: lembra de beber água (meta de garrafas configurável) e empurra para dormir no horário.
//! Todo o estado mora num único state.json na pasta de dados do app.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use std::{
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
    warned60: bool,
    warned30: bool,
    snoozes_used: u8,
    snooze_until: Option<String>,
    dismissed_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Store {
    settings: Settings,
    water: Water,
    night: Night,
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
    /// "idle" | "warn60" | "warn30" | "block" | "paused"
    phase: String,
    /// true quando a janela de dormir está na tela.
    blocking: bool,
    snoozes_left: u8,
    phrase: String,
    target: String,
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

/// Zera a contagem quando o dia muda. Devolve true se zerou.
fn roll_water(water: &mut Water, now: DateTime<Local>) -> bool {
    let today = now.date_naive().to_string();
    if water.date != today {
        water.date = today;
        water.bottles.clear();
        return true;
    }
    false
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
        let _ = tray.set_tooltip(Some(format!("Hábito — água {label}")));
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
        roll_water(&mut store.water, now);
        if add {
            if store.water.bottles.len() < store.settings.bottles_goal as usize * 2 {
                store.water.bottles.push(ts(now));
            }
        } else {
            store.water.bottles.pop();
        }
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
        rolled = roll_water(&mut store.water, now);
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
    if !s.sleep_enabled || now >= end || now < target - Duration::minutes(60) {
        return mk("idle", false);
    }
    if now < target - Duration::minutes(30) {
        return mk("warn60", false);
    }
    if now < target {
        return mk("warn30", false);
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
        let warn = match state.phase.as_str() {
            "warn60" if !store.night.warned60 => {
                store.night.warned60 = true;
                Some(60)
            }
            "warn30" if !store.night.warned30 => {
                store.night.warned30 = true;
                store.night.warned60 = true;
                Some(30)
            }
            _ => None,
        };
        if warn.is_some() {
            dirty = true;
        }
        if dirty {
            save_store(app, &store);
        }
        (state, warn)
    };
    match warn {
        Some(60) => notify(
            app,
            "Daqui a 1 hora é hora de dormir",
            &format!("Meta de hoje: {}. Vai fechando as coisas.", state.target),
        ),
        Some(_) => notify(
            app,
            "Faltam 30 minutos pra dormir",
            &format!("Às {} a tela de dormir aparece. Salva o que tiver aberto.", state.target),
        ),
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
    if roll_water(&mut store.water, Local::now()) {
        save_store(&app, &store);
    }
    let rt = st.rt.lock().unwrap();
    water_view(&store, &rt)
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

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    Ok(updater.check().await.map_err(|e| e.to_string())?.map(|u| u.version))
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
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

fn main() {
    tauri::Builder::default()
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
            let handle = app.handle().clone();
            let mut store = load_store(&handle);
            roll_water(&mut store.water, Local::now());
            if !store.settings.autostart_initialized {
                let _ = handle.autolaunch().enable();
                store.settings.autostart_initialized = true;
            }
            save_store(&handle, &store);
            let count = store.water.bottles.len();
            let goal = store.settings.bottles_goal;
            app.manage(AppState { store: Mutex::new(store), rt: Mutex::new(Runtime::default()) });

            if let Some(w) = app.get_webview_window("main") {
                keep_on_screen(&w);
            }

            let drink = MenuItem::with_id(app, "drink", format!("Tomei uma garrafa ({count}/{goal})"), true, None::<&str>)?;
            let open = MenuItem::with_id(app, "show", "Abrir", true, None::<&str>)?;
            let update = MenuItem::with_id(app, "update", "Verificar atualizações", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let exit = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&drink, &open, &update, &sep, &exit])?;
            app.manage(drink.clone());
            TrayIconBuilder::with_id("tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip(format!("Hábito — água {count}/{goal}"))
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
        .run(tauri::generate_context!())
        .expect("erro ao iniciar");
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
        assert_eq!(p(&store, d, 23, 0), "idle");
        assert_eq!(p(&store, next, 0, 10), "warn60");
        assert_eq!(p(&store, next, 0, 45), "warn30");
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
}
