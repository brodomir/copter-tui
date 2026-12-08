mod audio;

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use audio::AudioEngine;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use ratatui::Terminal;

const GRAVITY: f64 = 52.0;
const THRUST: f64 = 110.0;
const MAX_FALL_SPEED: f64 = 32.0;
const MAX_CLIMB_SPEED: f64 = -28.0;
const BASE_SCROLL_SPEED: f64 = 32.0;
const MAX_SCROLL_SPEED: f64 = 68.0;
const FALLBACK_THRUST_WINDOW: f64 = 0.28;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GameState {
    Ready,
    Playing,
    GameOver,
}

#[derive(Clone, Copy)]
struct Column {
    ceil: f64,
    floor: f64,
    obstacle: Option<(f64, f64)>,
}

struct Smoke {
    x: f64,
    y: f64,
    age: f64,
}

struct Rng(u64);

impl Rng {
    fn from_time() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn range(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * self.f64()
    }
}

struct TerminalGuard {
    kitty_enabled: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<(Self, Terminal<CrosstermBackend<Stdout>>)> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let kitty_enabled = execute!(
            stdout,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
        )
        .is_ok();
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok((Self { kitty_enabled }, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.kitty_enabled {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        let _ = disable_raw_mode();
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
}

struct Game {
    state: GameState,
    world_w: usize,
    world_h: f64,
    copter_x: usize,
    copter_y: f64,
    copter_vy: f64,
    thrust_held: bool,
    thrust_blend: f64,
    saw_release_event: bool,
    fallback_thrust_timer: f64,
    scroll_accum: f64,
    distance: f64,
    best_score: u64,
    columns: VecDeque<Column>,
    cols_since_obstacle: usize,
    active_obstacle: Option<(f64, f64, usize)>,
    ceil_vel: f64,
    floor_vel: f64,
    smoke: Vec<Smoke>,
    smoke_timer: f64,
    rotor_tick: f64,
    rng: Rng,
}

impl Game {
    fn new(term_w: u16, term_h: u16, best_score: u64) -> Self {
        let mut game = Self {
            state: GameState::Ready,
            world_w: term_w.max(20) as usize,
            world_h: (term_h.saturating_sub(2).max(10) * 2) as f64,
            copter_x: (term_w as usize / 5).clamp(6, 18),
            copter_y: 0.0,
            copter_vy: 0.0,
            thrust_held: false,
            thrust_blend: 0.0,
            saw_release_event: false,
            fallback_thrust_timer: 0.0,
            scroll_accum: 0.0,
            distance: 0.0,
            best_score,
            columns: VecDeque::new(),
            cols_since_obstacle: 0,
            active_obstacle: None,
            ceil_vel: 0.0,
            floor_vel: 0.0,
            smoke: Vec::new(),
            smoke_timer: 0.0,
            rotor_tick: 0.0,
            rng: Rng::from_time(),
        };
        game.reset(term_w, term_h);
        game
    }

    fn reset(&mut self, term_w: u16, term_h: u16) {
        self.world_w = term_w.max(20) as usize;
        self.world_h = (term_h.saturating_sub(2).max(10) * 2) as f64;
        self.copter_x = (self.world_w / 5).clamp(6, 18);
        self.copter_y = self.world_h * 0.5;
        self.copter_vy = 0.0;
        self.thrust_held = false;
        self.thrust_blend = 0.0;
        self.fallback_thrust_timer = 0.0;
        self.scroll_accum = 0.0;
        self.distance = 0.0;
        self.cols_since_obstacle = 0;
        self.active_obstacle = None;
        self.ceil_vel = 0.0;
        self.floor_vel = 0.0;
        self.smoke.clear();
        self.columns.clear();

        let init_ceil = (self.world_h * 0.14).max(2.0);
        let init_floor = self.world_h - init_ceil;
        for _ in 0..self.world_w {
            self.columns.push_back(Column {
                ceil: init_ceil,
                floor: init_floor,
                obstacle: None,
            });
        }
        self.state = GameState::Ready;
    }

    fn resize(&mut self, term_w: u16, term_h: u16) {
        let new_w = term_w.max(20) as usize;
        let new_h = (term_h.saturating_sub(2).max(10) * 2) as f64;
        if new_h != self.world_h && self.world_h > 0.0 {
            let scale = new_h / self.world_h;
            self.copter_y *= scale;
            for col in &mut self.columns {
                col.ceil *= scale;
                col.floor *= scale;
                if let Some((top, bot)) = col.obstacle.as_mut() {
                    *top *= scale;
                    *bot *= scale;
                }
            }
            self.world_h = new_h;
        }
        while self.columns.len() < new_w {
            let last = *self.columns.back().unwrap_or(&Column {
                ceil: 4.0,
                floor: new_h - 4.0,
                obstacle: None,
            });
            self.columns.push_back(Column {
                obstacle: None,
                ..last
            });
        }
        while self.columns.len() > new_w {
            self.columns.pop_front();
        }
        self.world_w = new_w;
        self.copter_x = (self.world_w / 5).clamp(6, 18);
    }

    fn score(&self) -> u64 {
        self.distance as u64
    }

    fn is_thrusting(&self) -> bool {
        if self.saw_release_event {
            self.thrust_held
        } else {
            self.thrust_held || self.fallback_thrust_timer > 0.0
        }
    }

    fn next_column(&mut self) -> Column {
        let prev = *self.columns.back().unwrap_or(&Column {
            ceil: 4.0,
            floor: self.world_h - 4.0,
            obstacle: None,
        });

        let difficulty = (self.distance / 600.0).min(1.0);
        let min_gap = (self.world_h * (0.48 - 0.18 * difficulty)).max(12.0);

        self.ceil_vel = (self.ceil_vel * 0.75 + self.rng.range(-0.9, 0.9)).clamp(-1.8, 1.8);
        self.floor_vel = (self.floor_vel * 0.75 + self.rng.range(-0.9, 0.9)).clamp(-1.8, 1.8);

        let mut ceil = (prev.ceil + self.ceil_vel).clamp(2.0, self.world_h - min_gap - 2.0);
        let mut floor = (prev.floor + self.floor_vel).clamp(ceil + min_gap, self.world_h - 2.0);

        if floor - ceil < min_gap {
            let mid = (ceil + floor) * 0.5;
            ceil = (mid - min_gap * 0.5).max(2.0);
            floor = (mid + min_gap * 0.5).min(self.world_h - 2.0);
        }

        if let Some((top, bot, rem)) = self.active_obstacle.take() {
            if rem > 1 {
                self.active_obstacle = Some((top, bot, rem - 1));
            }
            let clamped_top = top.max(ceil + 1.0);
            let clamped_bot = bot.min(floor - 1.0);
            let obstacle = if clamped_bot - clamped_top >= 2.0 {
                Some((clamped_top, clamped_bot))
            } else {
                None
            };
            return Column {
                ceil,
                floor,
                obstacle,
            };
        }

        self.cols_since_obstacle += 1;
        let spawn_interval = (34.0 - 14.0 * difficulty) as usize;
        let obstacle = if self.cols_since_obstacle >= spawn_interval && self.rng.f64() < 0.14 {
            self.cols_since_obstacle = 0;
            let gap = floor - ceil;
            let height_frac = 0.24 + 0.28 * difficulty;
            let min_clearance = 8.0;
            let max_obs_h = (gap - min_clearance).max(0.0);
            let obs_h = (gap * height_frac).clamp(4.0, 20.0).min(max_obs_h);
            let margin = 2.0;
            if gap > obs_h + margin * 2.0 && obs_h >= 3.0 {
                let top = self.rng.range(ceil + margin, floor - obs_h - margin);
                let bot = top + obs_h;
                let width = 4 + (self.rng.next_u64() % 3) as usize;
                self.active_obstacle = Some((top, bot, width - 1));
                Some((top, bot))
            } else {
                None
            }
        } else {
            None
        };

        Column {
            ceil,
            floor,
            obstacle,
        }
    }

    fn update(&mut self, dt: f64) -> bool {
        self.rotor_tick += dt * if self.is_thrusting() { 22.0 } else { 14.0 };
        if self.state != GameState::Playing {
            return false;
        }

        if self.fallback_thrust_timer > 0.0 {
            self.fallback_thrust_timer = (self.fallback_thrust_timer - dt).max(0.0);
        }

        let target_blend = if self.is_thrusting() { 1.0 } else { 0.0 };
        let blend_rate = (14.0 * dt).min(1.0);
        self.thrust_blend += (target_blend - self.thrust_blend) * blend_rate;

        let net_accel = GRAVITY - THRUST * self.thrust_blend;
        self.copter_vy += net_accel * dt;
        self.copter_vy = self.copter_vy.clamp(MAX_CLIMB_SPEED, MAX_FALL_SPEED);
        self.copter_y += self.copter_vy * dt;

        let scroll_speed = (BASE_SCROLL_SPEED + self.distance * 0.025).min(MAX_SCROLL_SPEED);
        self.scroll_accum += scroll_speed * dt;
        let steps = self.scroll_accum.floor() as usize;
        self.scroll_accum -= steps as f64;

        for _ in 0..steps {
            self.columns.pop_front();
            let col = self.next_column();
            self.columns.push_back(col);
            self.distance += 1.0;

            if self.check_collision() {
                self.crash();
                return true;
            }
        }

        if self.check_collision() {
            self.crash();
            return true;
        }

        self.smoke_timer += dt;
        if self.smoke_timer >= 0.045 {
            self.smoke_timer = 0.0;
            self.smoke.push(Smoke {
                x: self.copter_x.saturating_sub(4) as f64,
                y: self.copter_y,
                age: 0.0,
            });
        }

        for s in &mut self.smoke {
            s.x -= scroll_speed * dt;
            s.age += dt;
        }
        self.smoke.retain(|s| s.x >= 0.0 && s.age < 0.55);
        false
    }

    fn check_collision(&self) -> bool {
        let hitbox_cols = [
            self.copter_x.saturating_sub(2),
            self.copter_x.saturating_sub(1),
            self.copter_x,
            (self.copter_x + 1).min(self.world_w.saturating_sub(1)),
            (self.copter_x + 2).min(self.world_w.saturating_sub(1)),
        ];
        let copter_top = self.copter_y - 1.6;
        let copter_bot = self.copter_y + 1.2;

        for &cx in &hitbox_cols {
            if let Some(col) = self.columns.get(cx) {
                if copter_top <= col.ceil || copter_bot >= col.floor {
                    return true;
                }
                if let Some((obs_top, obs_bot)) = col.obstacle {
                    if copter_bot >= obs_top && copter_top <= obs_bot {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn crash(&mut self) {
        self.state = GameState::GameOver;
        let score = self.score();
        if score > self.best_score {
            self.best_score = score;
            save_best_score(score);
        }
    }
}

struct CopterWidget<'a> {
    game: &'a Game,
    sound_status: &'a str,
}

impl Widget for CopterWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < 10 || area.height < 6 {
            return;
        }

        let hud_y = area.y;
        let play_y = area.y + 1;
        let play_h = area.height.saturating_sub(1);

        let thrust_tag = if self.game.is_thrusting() {
            "▲ THRUST"
        } else {
            "▼ GLIDE "
        };
        let hud = format!(
            " COPTER TUI │ Score: {:>5} │ Best: {:>5} │ {} │ {} │ Space/Up: Climb  M: Mute  R: Restart  Q: Quit ",
            self.game.score(),
            self.game.best_score,
            thrust_tag,
            self.sound_status
        );
        buf.set_stringn(
            area.x,
            hud_y,
            &hud,
            area.width as usize,
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
        for x in (area.x + hud.chars().count() as u16)..(area.x + area.width) {
            if let Some(cell) = buf.cell_mut((x, hud_y)) {
                cell.set_char(' ').set_bg(Color::Cyan);
            }
        }

        let cave_style = Style::default().fg(Color::Green);
        let obs_style = Style::default().fg(Color::LightGreen);

        for (i, col) in self.game.columns.iter().enumerate() {
            let x = area.x + i as u16;
            if x >= area.x + area.width {
                break;
            }
            for row in 0..play_h {
                let sub_top = (row * 2) as f64;
                let sub_bot = sub_top + 1.0;

                let top_cave = sub_top < col.ceil || sub_top >= col.floor;
                let bot_cave = sub_bot < col.ceil || sub_bot >= col.floor;

                let (top_obs, bot_obs) = if let Some((ot, ob)) = col.obstacle {
                    (
                        sub_top >= ot && sub_top <= ob,
                        sub_bot >= ot && sub_bot <= ob,
                    )
                } else {
                    (false, false)
                };

                let top_solid = top_cave || top_obs;
                let bot_solid = bot_cave || bot_obs;

                let (ch, style) = match (top_solid, bot_solid) {
                    (true, true) => ('█', if top_obs || bot_obs { obs_style } else { cave_style }),
                    (true, false) => ('▀', if top_obs { obs_style } else { cave_style }),
                    (false, true) => ('▄', if bot_obs { obs_style } else { cave_style }),
                    (false, false) => continue,
                };

                if let Some(cell) = buf.cell_mut((x, play_y + row)) {
                    cell.set_char(ch).set_style(style);
                }
            }
        }

        for s in &self.game.smoke {
            let sx = area.x + s.x.round() as u16;
            let sy = play_y + (s.y / 2.0).floor() as u16;
            if sx < area.x + area.width && sy >= play_y && sy < play_y + play_h {
                let (ch, color) = if s.age < 0.18 {
                    ('█', Color::Gray)
                } else if s.age < 0.36 {
                    ('▓', Color::DarkGray)
                } else {
                    ('░', Color::DarkGray)
                };
                if let Some(cell) = buf.cell_mut((sx, sy)) {
                    cell.set_char(ch).set_fg(color);
                }
            }
        }

        draw_block_copter(buf, area, play_y, play_h, self.game);

        if self.game.state == GameState::Ready {
            let msg = " Hold SPACE / UP to climb — Release to glide ";
            let mx = area.x + area.width.saturating_sub(msg.len() as u16) / 2;
            let my = play_y + play_h / 2;
            buf.set_string(
                mx,
                my,
                msg,
                Style::default()
                    .fg(Color::Yellow)
                    .bg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            );
        } else if self.game.state == GameState::GameOver {
            let msg = format!(
                " CRASHED! Score: {} (Best: {}) — SPACE / R to retry ",
                self.game.score(),
                self.game.best_score
            );
            let mx = area.x + area.width.saturating_sub(msg.len() as u16) / 2;
            let my = play_y + play_h / 2;
            buf.set_string(
                mx,
                my,
                &msg,
                Style::default()
                    .fg(Color::White)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD),
            );
        }
    }
}

fn draw_block_copter(buf: &mut Buffer, area: Rect, play_y: u16, play_h: u16, game: &Game) {
    let cy = play_y + (game.copter_y / 2.0).floor() as u16;
    let cx = area.x + game.copter_x as u16;
    if cy < play_y || cy >= play_y + play_h || cx < area.x + 3 || cx + 3 >= area.x + area.width {
        return;
    }

    if game.state == GameState::GameOver {
        let boom_style = Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD);
        if cy > play_y {
            buf.set_string(cx - 2, cy - 1, "▄▀█▀▄", Style::default().fg(Color::Yellow));
        }
        buf.set_string(cx - 2, cy, "█*█*█", boom_style);
        return;
    }

    let rotor_style = Style::default().fg(Color::Yellow);
    let body_style = Style::default()
        .fg(Color::LightCyan)
        .add_modifier(Modifier::BOLD);
    let glass_style = Style::default()
        .fg(Color::White)
        .bg(Color::Blue)
        .add_modifier(Modifier::BOLD);
    let skid_style = Style::default().fg(Color::DarkGray);

    if cy > play_y {
        let frame = (game.rotor_tick as usize) % 4;
        let top_cells: [(char, Style); 7] = match frame {
            0 => [
                (' ', rotor_style),
                ('▀', rotor_style),
                ('▀', rotor_style),
                ('█', body_style),
                ('█', body_style),
                ('▀', rotor_style),
                ('▀', rotor_style),
            ],
            2 => [
                (' ', rotor_style),
                (' ', rotor_style),
                (' ', rotor_style),
                ('█', body_style),
                ('█', body_style),
                (' ', rotor_style),
                (' ', rotor_style),
            ],
            _ => [
                (' ', rotor_style),
                (' ', rotor_style),
                ('▀', rotor_style),
                ('█', body_style),
                ('█', body_style),
                ('▀', rotor_style),
                (' ', rotor_style),
            ],
        };
        for (dx, (ch, style)) in top_cells.into_iter().enumerate() {
            if ch != ' ' {
                if let Some(cell) = buf.cell_mut((cx - 3 + dx as u16, cy - 1)) {
                    cell.set_char(ch).set_style(style);
                }
            }
        }
    }

    let tail_ch = if (game.rotor_tick as usize) % 2 == 0 {
        '▀'
    } else {
        '▄'
    };
    let mid_cells: [(char, Style); 7] = [
        (tail_ch, rotor_style),
        ('▀', body_style),
        ('█', body_style),
        ('█', body_style),
        ('▀', glass_style),
        ('█', body_style),
        ('▄', body_style),
    ];
    for (dx, (ch, style)) in mid_cells.into_iter().enumerate() {
        if let Some(cell) = buf.cell_mut((cx - 3 + dx as u16, cy)) {
            cell.set_char(ch).set_style(style);
        }
    }

    if cy + 1 < play_y + play_h {
        buf.set_string(cx - 1, cy + 1, "▀▀▀▀", skid_style);
    }
}

fn highscore_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".local/share/copter-tui")
            .join("highscore")
    })
}

fn load_best_score() -> u64 {
    highscore_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn save_best_score(score: u64) {
    if let Some(path) = highscore_path() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, score.to_string());
    }
}

fn is_climb_key(code: KeyCode) -> bool {
    matches!(code, KeyCode::Char(' ') | KeyCode::Up | KeyCode::Char('w'))
}

fn main() -> io::Result<()> {
    let (_guard, mut terminal) = TerminalGuard::enter()?;
    let audio = AudioEngine::new();
    let size = terminal.size()?;
    let mut game = Game::new(size.width, size.height, load_best_score());
    let mut last_frame = Instant::now();

    loop {
        let now = Instant::now();
        let dt = (now - last_frame).as_secs_f64().min(0.05);
        last_frame = now;

        while event::poll(Duration::from_millis(0))? {
            match event::read()? {
                Event::Resize(w, h) => game.resize(w, h),
                Event::Key(KeyEvent {
                    code,
                    modifiers,
                    kind,
                    ..
                }) => {
                    if code == KeyCode::Char('q')
                        || code == KeyCode::Esc
                        || (code == KeyCode::Char('c')
                            && modifiers.contains(KeyModifiers::CONTROL))
                    {
                        return Ok(());
                    }

                    if code == KeyCode::Char('m') && kind == KeyEventKind::Press {
                        audio.toggle_mute();
                        continue;
                    }

                    if code == KeyCode::Char('r') && kind == KeyEventKind::Press {
                        let s = terminal.size()?;
                        game.reset(s.width, s.height);
                        continue;
                    }

                    if is_climb_key(code) {
                        match kind {
                            KeyEventKind::Press => match game.state {
                                GameState::Ready => {
                                    game.state = GameState::Playing;
                                    game.thrust_held = true;
                                    game.fallback_thrust_timer = FALLBACK_THRUST_WINDOW;
                                }
                                GameState::Playing => {
                                    game.thrust_held = true;
                                    game.fallback_thrust_timer = FALLBACK_THRUST_WINDOW;
                                }
                                GameState::GameOver => {
                                    let s = terminal.size()?;
                                    game.reset(s.width, s.height);
                                }
                            },
                            KeyEventKind::Repeat => {
                                game.thrust_held = true;
                                game.fallback_thrust_timer = FALLBACK_THRUST_WINDOW;
                            }
                            KeyEventKind::Release => {
                                game.saw_release_event = true;
                                game.thrust_held = false;
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let crashed = game.update(dt);
        if crashed {
            audio.play_crash();
        }
        audio.set_state(game.state == GameState::Playing, game.is_thrusting());

        let sound_status = if !audio.is_available() {
            "♪ N/A"
        } else if audio.is_muted() {
            "♪ OFF"
        } else {
            "♪ ON "
        };

        terminal.draw(|f| {
            f.render_widget(
                CopterWidget {
                    game: &game,
                    sound_status,
                },
                f.area(),
            )
        })?;

        let elapsed = Instant::now() - now;
        if let Some(rem) = Duration::from_millis(16).checked_sub(elapsed) {
            std::thread::sleep(rem);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cave_remains_passable_over_many_columns() {
        let mut game = Game::new(80, 24, 0);
        for _ in 0..1000 {
            let col = game.next_column();
            assert!(col.floor - col.ceil >= 11.9, "gap too small: {:?}", col.ceil);
            if let Some((ot, ob)) = col.obstacle {
                assert!(ot > col.ceil && ob < col.floor);
            }
            game.columns.pop_front();
            game.columns.push_back(col);
            game.distance += 1.0;
        }
    }

    #[test]
    fn collision_detects_ceiling_floor_and_obstacle() {
        let mut game = Game::new(80, 24, 0);
        assert!(!game.check_collision());

        game.copter_y = 1.0;
        assert!(game.check_collision(), "should collide with ceiling");

        game.copter_y = game.world_h - 1.0;
        assert!(game.check_collision(), "should collide with floor");

        game.copter_y = game.world_h * 0.5;
        game.columns[game.copter_x].obstacle =
            Some((game.copter_y - 2.0, game.copter_y + 2.0));
        assert!(game.check_collision(), "should collide with obstacle");
    }

    #[test]
    fn bricks_are_multi_column_wide() {
        let mut game = Game::new(80, 30, 0);
        let mut max_run = 0usize;
        let mut current_run = 0usize;
        for _ in 0..2000 {
            let col = game.next_column();
            if col.obstacle.is_some() {
                current_run += 1;
                max_run = max_run.max(current_run);
            } else {
                current_run = 0;
            }
            game.columns.pop_front();
            game.columns.push_back(col);
            game.distance += 1.0;
        }
        assert!(max_run >= 4, "expected bricks >= 4 cols wide, got {}", max_run);
    }
}
