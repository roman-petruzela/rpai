//! The android-butler head: an SDF model raymarched into ASCII, with
//! expressions, a monocle, collar and bow tie, and six nerve ports.
//!
//! The model is original; only the technique (raymarching a signed distance
//! field into a luminance ramp) is classic.

use std::f32::consts::PI;

use rpai_proto::AssistantState;

use crate::{
    canvas::Canvas,
    category::{COLORS, COUNT},
    color::{clamp, mix, Rgb, ICE, RED, WHITE},
    rng::Rng,
    scene::bez,
};

const RAMP: &[u8] = b".'`^,:;Il!i~+_-?][}{1)(|/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
const OY: f32 = -0.22;
const GOLD: Rgb = [245.0, 205.0, 120.0];
const SUIT: Rgb = [150.0, 165.0, 185.0];
/// Terminal cell width/height.
const ASPECT: f32 = 0.5;

/// Anchor points of the six nerve ports on the skull (model space).
const PORTS: [[f32; 3]; COUNT] = [
    [-0.6, 0.34, 0.2],
    [0.6, 0.34, 0.2],
    [0.0, 0.97, 0.08],
    [-0.42, 0.72, -0.38],
    [0.42, 0.72, -0.38],
    [0.0, 0.3, -0.72],
];

#[derive(Clone, Copy, Debug)]
pub struct Expr {
    pub smile: f32,
    pub skew: f32,
    pub open: f32,
    pub wide: f32,
    pub b_il: f32,
    pub b_ol: f32,
    pub b_ir: f32,
    pub b_or: f32,
    pub roll: f32,
}

impl Expr {
    pub const CALM: Expr = Expr {
        smile: 0.5,
        skew: 0.22,
        open: 0.0,
        wide: 0.0,
        b_il: 0.0,
        b_ol: 0.0,
        b_ir: 0.03,
        b_or: 0.07,
        roll: 0.06,
    };

    fn approach(&mut self, target: &Expr, k: f32) {
        let k_open = 0.6f32.max(k);
        self.smile += (target.smile - self.smile) * k;
        self.skew += (target.skew - self.skew) * k;
        self.open += (target.open - self.open) * k_open;
        self.wide += (target.wide - self.wide) * k;
        self.b_il += (target.b_il - self.b_il) * k;
        self.b_ol += (target.b_ol - self.b_ol) * k;
        self.b_ir += (target.b_ir - self.b_ir) * k;
        self.b_or += (target.b_or - self.b_or) * k;
        self.roll += (target.roll - self.roll) * k;
    }
}

/// Short-lived mood layered on top of the assistant state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mood {
    #[default]
    None,
    /// Working with a tool or the web.
    Focused,
    /// Just stored or recalled something.
    Satisfied,
}

#[derive(Clone, Copy)]
struct Cell {
    c: u8,
    r: u8,
    lum: f32,
    rim: f32,
    gold: bool,
}

pub struct FiberPulse {
    pub port: usize,
    pub t: f32,
    /// +1 flows from head to hub, -1 from hub to head.
    pub dir: f32,
    pub speed: f32,
}

/// What the head needs from the scene each frame.
pub struct HeadInput {
    pub state: AssistantState,
    pub mood: Mood,
    /// Screen position (sub-pixels) of the focused hub, if any.
    pub focus: Option<(f32, f32)>,
    /// 0..1 energy of the token stream (drives lip-sync).
    pub speech: f32,
    pub canvas_w: f32,
    pub canvas_h: f32,
    /// Screen positions (sub-pixels) of the six hubs.
    pub hubs: [(f32, f32); COUNT],
}

pub struct Head {
    pub expr: Expr,
    yaw: f32,
    pitch: f32,
    yaw_t: f32,
    pitch_t: f32,
    look_timer: f32,
    cells: Vec<Cell>,
    freeze: u8,
    shift: i32,
    blink_timer: f32,
    tick_timer: f32,
    tick: Option<(u8, f32)>,
    pub glow: f32,
    port_flash: [f32; COUNT],
    /// `map[hub] = port` assignment.
    map: [usize; COUNT],
    map_timer: f32,
    pub fibers: Vec<FiberPulse>,
    frame: u64,
    // Layout of the head on the canvas (cells).
    hc: usize,
    hr: usize,
    c0: i32,
    r0: i32,
    time: f32,
}

#[derive(Clone, Copy)]
struct Rot {
    cy: f32,
    sy: f32,
    cp: f32,
    sp: f32,
    cr: f32,
    sr: f32,
}

impl Rot {
    fn new(yaw: f32, pitch: f32, roll: f32) -> Self {
        Self {
            cy: yaw.cos(),
            sy: yaw.sin(),
            cp: pitch.cos(),
            sp: pitch.sin(),
            cr: roll.cos(),
            sr: roll.sin(),
        }
    }

    /// World to model space.
    fn inv(&self, x: f32, y: f32, z: f32) -> [f32; 3] {
        let (x, z) = (x * self.cy - z * self.sy, x * self.sy + z * self.cy);
        let (y, z) = (y * self.cp + z * self.sp, -y * self.sp + z * self.cp);
        let (x, y) = (x * self.cr + y * self.sr, -x * self.sr + y * self.cr);
        [x, y, z]
    }

    /// Model to world space.
    fn fwd(&self, x: f32, y: f32, z: f32) -> [f32; 3] {
        let (x, y) = (x * self.cr - y * self.sr, x * self.sr + y * self.cr);
        let (y, z) = (y * self.cp - z * self.sp, y * self.sp + z * self.cp);
        let (x, z) = (x * self.cy + z * self.sy, -x * self.sy + z * self.cy);
        [x, y, z]
    }
}

fn ell(x: f32, y: f32, z: f32, a: f32, b: f32, c: f32) -> f32 {
    let (xa, yb, zc) = (x / a, y / b, z / c);
    let k0 = (xa * xa + yb * yb + zc * zc).sqrt();
    let k1 = (xa * xa / (a * a) + yb * yb / (b * b) + zc * zc / (c * c))
        .sqrt()
        .max(1e-6);
    k0 * (k0 - 1.0) / k1
}

fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

fn hyp2(a: f32, b: f32) -> f32 {
    (a * a + b * b).sqrt()
}

fn hyp3(a: f32, b: f32, c: f32) -> f32 {
    (a * a + b * b + c * c).sqrt()
}

/// Signed distance to the head. The flag tells whether the nearest surface is the monocle.
fn sdf(px: f32, py: f32, pz: f32, e: &Expr) -> (f32, bool) {
    let ax = px.abs();
    let right = px >= 0.0;
    let mut d = ell(px, py - 0.18, pz, 0.64, 0.8, 0.72);
    d = smin(d, ell(px, py + 0.36, pz - 0.1, 0.47, 0.42, 0.55), 0.25);
    d = smin(d, ell(px, py + 0.78, pz - 0.3, 0.15, 0.13, 0.15), 0.2);
    d = smin(
        d,
        ell(ax - 0.39, py + 0.02, pz - 0.38, 0.19, 0.13, 0.24),
        0.12,
    );
    d = smin(
        d,
        ell(ax - 0.66, py - 0.02, pz - 0.02, 0.07, 0.17, 0.12),
        0.06,
    );
    let (b_i, b_o) = if right {
        (e.b_ir, e.b_or)
    } else {
        (e.b_il, e.b_ol)
    };
    d = smin(
        d,
        ell(ax - 0.15, py - (0.33 + b_i), pz - 0.63, 0.085, 0.035, 0.07),
        0.05,
    );
    d = smin(
        d,
        ell(ax - 0.33, py - (0.34 + b_o), pz - 0.57, 0.1, 0.035, 0.07),
        0.05,
    );
    d = -smin(
        -d,
        ell(ax - 0.24, py - 0.17, pz - 0.66, 0.14, 0.095, 0.16),
        0.06,
    );
    d = d.min(hyp3(ax - 0.24, py - 0.16, pz - 0.57) - 0.095);
    d = smin(d, ell(px, py, pz - 0.72, 0.05, 0.19, 0.1), 0.05);
    d = smin(d, ell(px, py + 0.17, pz - 0.77, 0.07, 0.055, 0.065), 0.04);
    d = smin(
        d,
        ell(px, py + 0.46, pz - 0.66, 0.24 + e.wide * 0.5, 0.065, 0.08),
        0.05,
    );
    let yy = py + 0.46 - e.smile * px * px * 2.4 - e.skew * px;
    d = -smin(
        -d,
        ell(px, yy, pz - 0.72, 0.24 + e.wide, 0.012 + e.open * 0.1, 0.2),
        0.03,
    );
    d = smin(d, ell(px, py + 1.05, pz + 0.05, 0.26, 0.45, 0.26), 0.15);
    let qx = hyp2(px - 0.24, py - 0.165) - 0.155;
    let m = hyp2(qx, pz - 0.72) - 0.018;
    (d.min(m), m < d)
}

impl Head {
    pub fn new() -> Self {
        Self {
            expr: Expr::CALM,
            yaw: 0.0,
            pitch: 0.0,
            yaw_t: 0.0,
            pitch_t: 0.0,
            look_timer: 0.0,
            cells: Vec::new(),
            freeze: 0,
            shift: 0,
            blink_timer: 2.0,
            tick_timer: 3.0,
            tick: None,
            glow: 0.0,
            port_flash: [0.0; COUNT],
            map: [0, 1, 2, 3, 4, 5],
            map_timer: 0.0,
            fibers: Vec::new(),
            frame: 0,
            hc: 48,
            hr: 26,
            c0: 0,
            r0: 0,
            time: 0.0,
        }
    }

    /// Head size and position for a canvas of `cols` x `rows`.
    fn layout(&mut self, cols: usize, rows: usize) {
        let hr = ((rows as f32 * 0.56) as usize).clamp(10, 34);
        let hc = (hr as f32 * 1.85) as usize;
        self.hr = hr;
        self.hc = hc;
        self.c0 = (cols / 2) as i32 - (hc / 2) as i32;
        self.r0 = (rows / 2) as i32 - (hr / 2) as i32 + 1;
    }

    /// Head centre in canvas sub-pixels.
    pub fn center(&self) -> (f32, f32) {
        (
            (self.c0 as f32 + self.hc as f32 / 2.0) * 2.0,
            (self.r0 as f32 + self.hr as f32 * 0.4) * 4.0,
        )
    }

    pub fn flash_port(&mut self, port: usize) {
        self.port_flash[port.min(COUNT - 1)] = 1.0;
        self.glow = 1.0;
    }

    pub fn spawn_fiber(&mut self, hub: usize, dir: f32, speed: f32) {
        if self.fibers.len() < 40 {
            self.fibers.push(FiberPulse {
                port: self.map[hub.min(COUNT - 1)],
                t: if dir > 0.0 { 0.0 } else { 1.0 },
                dir,
                speed,
            });
        }
    }

    fn hub_of_port(&self, port: usize) -> usize {
        self.map.iter().position(|p| *p == port).unwrap_or(0)
    }

    /// Advances expression, gaze and fibers. Returns hubs that received a
    /// signal this frame (to cascade) and whether the head received one.
    pub fn update(&mut self, dt: f32, input: &HeadInput, rng: &mut Rng) -> Vec<usize> {
        self.time += dt;
        self.frame += 1;
        let t = self.time;
        let mut target = Expr::CALM;

        // Personality tics while idle.
        if input.state == AssistantState::Idle && input.mood == Mood::None {
            self.tick_timer -= dt;
            if self.tick_timer < 0.0 && self.tick.is_none() {
                let kind = rng.below(4) as u8;
                self.tick = Some((kind, if kind == 1 { 0.9 } else { 1.4 }));
                self.tick_timer = rng.range(3.0, 6.0);
            }
        } else {
            self.tick = None;
        }
        self.look_timer -= dt;
        let mut look_yaw = 0.0;
        let look_pitch = 0.0;
        if let Some((kind, left)) = self.tick.as_mut() {
            *left -= dt;
            match *kind {
                0 => {
                    target.b_il = 0.05;
                    target.b_ol = 0.08;
                }
                1 => {
                    target.smile = 1.0;
                    target.wide = 0.1;
                    target.skew = 0.1;
                }
                2 => look_yaw = if (t * 0.7).sin() > 0.0 { 0.5 } else { -0.5 },
                _ => target.roll = 0.18,
            }
            if *left <= 0.0 {
                self.tick = None;
            }
        }

        match input.state {
            AssistantState::Thinking | AssistantState::Queued => {
                target = Expr {
                    smile: 0.05,
                    skew: 0.1,
                    open: 0.0,
                    wide: -0.07,
                    b_il: -0.03,
                    b_ol: 0.03,
                    b_ir: -0.03,
                    b_or: 0.04,
                    roll: -0.08,
                };
                if self.look_timer < 0.0 {
                    self.yaw_t = rng.range(-0.45, 0.45);
                    self.pitch_t = rng.range(-0.4, -0.15);
                    self.look_timer = rng.range(0.5, 1.0);
                }
            }
            AssistantState::Tool => {
                target = Expr {
                    smile: 0.1,
                    skew: 0.05,
                    open: 0.0,
                    wide: -0.03,
                    b_il: -0.025,
                    b_ol: -0.01,
                    b_ir: -0.025,
                    b_or: -0.01,
                    roll: 0.0,
                };
            }
            AssistantState::Speaking => {
                let amp = (t * 13.0).sin().max(0.0) * (t * 4.7).sin().abs() * input.speech;
                target = Expr {
                    smile: 0.35,
                    skew: 0.15,
                    open: clamp(amp + input.speech * 0.15, 0.0, 1.0),
                    wide: 0.0,
                    b_il: amp * 0.03,
                    b_ol: amp * 0.02,
                    b_ir: 0.03 + amp * 0.03,
                    b_or: 0.07,
                    roll: 0.04 + (t * 0.8).sin() * 0.04,
                };
            }
            AssistantState::Error => {
                target = Expr {
                    smile: -0.7,
                    skew: -0.15,
                    open: 0.08,
                    wide: 0.0,
                    b_il: 0.05,
                    b_ol: -0.02,
                    b_ir: 0.05,
                    b_or: -0.02,
                    roll: -0.05,
                };
                self.pitch_t = 0.1;
                self.yaw_t = 0.0;
            }
            AssistantState::Paused => {
                target.smile = 0.0;
                target.skew = 0.0;
                target.b_il = -0.04;
                target.b_ir = -0.04;
                target.b_ol = -0.03;
                target.b_or = -0.03;
            }
            AssistantState::Idle => {
                self.yaw_t = look_yaw;
                self.pitch_t = look_pitch;
            }
        }
        match input.mood {
            Mood::Satisfied if input.state != AssistantState::Error => {
                target.smile = 0.6;
                target.skew = 0.1;
                target.b_il = 0.04;
                target.b_ol = 0.05;
                target.b_ir = 0.05;
                target.b_or = 0.08;
            }
            Mood::Focused if input.state != AssistantState::Error => {
                target.smile = 0.1;
                target.skew = 0.05;
                target.b_il = -0.025;
                target.b_ol = -0.01;
                target.b_ir = -0.025;
                target.b_or = -0.01;
            }
            _ => {}
        }
        if let Some((fx, fy)) = input.focus {
            let (hx, hy) = self.center();
            self.yaw_t = clamp((fx - hx) / input.canvas_w * 2.2, -0.9, 0.9);
            self.pitch_t = clamp((fy - hy) / input.canvas_h * 1.4, -0.45, 0.45);
        }

        self.expr.approach(&target, 0.22);
        let k_yaw = if input.state == AssistantState::Thinking {
            0.3
        } else {
            0.14
        };
        self.yaw += (self.yaw_t - self.yaw) * k_yaw;
        self.pitch += (self.pitch_t - self.pitch) * 0.14;

        self.blink_timer -= dt;
        if self.blink_timer < -0.12 {
            self.blink_timer = rng.range(2.5, 5.5);
        }
        self.glow *= 0.2f32.powf(dt);
        for f in &mut self.port_flash {
            *f *= 0.1f32.powf(dt);
        }

        // Port to hub assignment: re-evaluated every ~0.6 s, switched only
        // when clearly better, so fibers do not cross or flicker.
        self.map_timer -= dt;
        if self.map_timer < 0.0 {
            self.map_timer = 0.6;
            self.reassign(input);
        }

        // Fiber pulses.
        let mut hubs_hit = Vec::new();
        let mut head_hit = false;
        for f in &mut self.fibers {
            f.t += f.dir * f.speed * dt * 1.1;
        }
        let map = self.map;
        self.fibers.retain(|f| {
            if f.t >= 1.0 {
                hubs_hit.push(map.iter().position(|p| *p == f.port).unwrap_or(0));
                false
            } else if f.t <= 0.0 {
                head_hit = true;
                false
            } else {
                true
            }
        });
        if head_hit {
            self.glow = 1.0;
        }
        hubs_hit
    }

    fn port_angles(&self, input: &HeadInput) -> [f32; COUNT] {
        let rot = Rot::new(self.yaw, self.pitch, self.expr.roll);
        let (hx, hy) = self.center();
        let mut out = [0.0; COUNT];
        for (i, a) in PORTS.iter().enumerate() {
            let [x, y, z] = rot.fwd(a[0], a[1], a[2]);
            let (px, py) = self.project(x, y, z);
            let _ = input;
            out[i] = (py - hy).atan2(px - hx);
        }
        out
    }

    fn reassign(&mut self, input: &HeadInput) {
        let (hx, hy) = self.center();
        let hub_ang: Vec<f32> = input
            .hubs
            .iter()
            .map(|h| (h.1 - hy).atan2(h.0 - hx))
            .collect();
        let port_ang = self.port_angles(input);
        let mut hub_order: Vec<usize> = (0..COUNT).collect();
        let mut port_order: Vec<usize> = (0..COUNT).collect();
        hub_order.sort_by(|a, b| hub_ang[*a].total_cmp(&hub_ang[*b]));
        port_order.sort_by(|a, b| port_ang[*a].total_cmp(&port_ang[*b]));
        let diff = |a: f32, b: f32| ((a - b + PI).rem_euclid(2.0 * PI) - PI).abs();
        let cost = |map: &[usize; COUNT]| -> f32 {
            (0..COUNT).map(|h| diff(hub_ang[h], port_ang[map[h]])).sum()
        };
        let mut best = self.map;
        let mut best_cost = f32::MAX;
        for rot in 0..COUNT {
            let mut candidate = [0; COUNT];
            for k in 0..COUNT {
                candidate[hub_order[k]] = port_order[(k + rot) % COUNT];
            }
            let c = cost(&candidate);
            if c < best_cost {
                best_cost = c;
                best = candidate;
            }
        }
        if best_cost < cost(&self.map) * 0.8 {
            self.map = best;
        }
    }

    /// Projects a world-space head point to canvas sub-pixels (with stutter offset).
    fn project(&self, x: f32, y: f32, z: f32) -> (f32, f32) {
        let q = 2.4 / (3.2 - z);
        let half = self.hr as f32 / 2.0;
        let col = self.c0 as f32 + x * q * half / ASPECT + self.hc as f32 / 2.0 - 0.5;
        let row = self.r0 as f32 + half - (y - OY) * q * half - 0.5;
        ((col + self.shift as f32) * 2.0 + 1.0, row * 4.0 + 2.0)
    }

    fn cell_pos(&self, x: f32, y: f32, z: f32) -> (i32, i32) {
        let q = 2.4 / (3.2 - z);
        let half = self.hr as f32 / 2.0;
        let col = self.c0 as f32 + x * q * half / ASPECT + self.hc as f32 / 2.0 - 0.5;
        let row = self.r0 as f32 + half - (y - OY) * q * half - 0.5;
        (col.round() as i32 + self.shift, row.round() as i32)
    }

    /// Raymarches the head into `self.cells`.
    fn raymarch(&mut self) {
        let rot = Rot::new(self.yaw, self.pitch, self.expr.roll);
        let light = rot.inv(-0.5, 0.55, 0.68);
        let origin = rot.inv(0.0, OY, 3.2);
        let (hc, hr) = (self.hc, self.hr);
        self.cells.clear();
        for r in 0..hr {
            for c in 0..hc {
                let u = (c as f32 + 0.5 - hc as f32 / 2.0) / (hr as f32 / 2.0) * ASPECT;
                let v = -(r as f32 + 0.5 - hr as f32 / 2.0) / (hr as f32 / 2.0);
                let l = hyp3(u, v, 2.4);
                let dir = rot.inv(u / l, v / l, -2.4 / l);
                let (ox, oy, oz) = (origin[0], origin[1], origin[2]);
                // Bounding sphere.
                let (cx, cy, cz) = (ox, oy + 0.25, oz);
                let b = cx * dir[0] + cy * dir[1] + cz * dir[2];
                let cc = cx * cx + cy * cy + cz * cz - 2.25;
                let disc = b * b - cc;
                if disc < 0.0 {
                    continue;
                }
                let mut t = (-b - disc.sqrt()).max(0.0);
                let mut hit = false;
                let (mut px, mut py, mut pz) = (0.0, 0.0, 0.0);
                for _ in 0..34 {
                    px = ox + dir[0] * t;
                    py = oy + dir[1] * t;
                    pz = oz + dir[2] * t;
                    let (d, _) = sdf(px, py, pz, &self.expr);
                    if d < 0.004 {
                        hit = true;
                        break;
                    }
                    t += d * 0.92;
                    if t > 5.0 {
                        break;
                    }
                }
                if !hit {
                    continue;
                }
                let (_, gold) = sdf(px, py, pz, &self.expr);
                let e = 0.01;
                let a = sdf(px + e, py - e, pz - e, &self.expr).0;
                let b2 = sdf(px - e, py - e, pz + e, &self.expr).0;
                let c3 = sdf(px - e, py + e, pz - e, &self.expr).0;
                let d4 = sdf(px + e, py + e, pz + e, &self.expr).0;
                let (mut nx, mut ny, mut nz) =
                    (a - b2 - c3 + d4, -a - b2 + c3 + d4, -a + b2 - c3 + d4);
                let nl = hyp3(nx, ny, nz).max(1e-6);
                nx /= nl;
                ny /= nl;
                nz /= nl;
                let lum = (nx * light[0] + ny * light[1] + nz * light[2]).max(0.0) * 0.85 + 0.14;
                let spec = (nx * (light[0] - dir[0]) / 2.0
                    + ny * (light[1] - dir[1]) / 2.0
                    + nz * (light[2] - dir[2]) / 2.0)
                    .max(0.0)
                    .powf(24.0);
                let rim = (1.0 - (-(nx * dir[0] + ny * dir[1] + nz * dir[2])).max(0.0)).powf(2.6);
                self.cells.push(Cell {
                    c: c as u8,
                    r: r as u8,
                    lum: (lum + spec * 0.6 + rim * 0.2).min(1.0),
                    rim,
                    gold,
                });
            }
        }
    }

    /// Draws the head, fibers, ports, collar and bow tie.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        input: &HeadInput,
        state_color: Rgb,
        quality: u8,
        t: f32,
        rng: &mut Rng,
        focus_cat: Option<usize>,
        assemble: f32,
    ) {
        self.layout(canvas.cols, canvas.rows);
        let error = input.state == AssistantState::Error;
        // Recompute only every second frame (every fourth at low quality), with rare stutter.
        let every = if quality == 0 { 4 } else { 2 };
        if self.freeze > 0 {
            self.freeze -= 1;
        } else if self.frame.is_multiple_of(every) || self.cells.is_empty() {
            self.raymarch();
            self.shift = 0;
            if rng.chance(if error { 0.06 } else { 0.015 }) {
                self.freeze = 2 + rng.below(4) as u8;
                self.shift = *rng.pick(&[-1, 1, 2]);
            }
        }

        let rot = Rot::new(self.yaw, self.pitch, self.expr.roll);
        let hs = self.hr as f32 / 26.0;

        // Port positions.
        let mut ports = [(0.0f32, 0.0f32, 0.0f32); COUNT];
        for (i, a) in PORTS.iter().enumerate() {
            let [x, y, z] = rot.fwd(a[0], a[1], a[2]);
            let (px, py) = self.project(x, y, z);
            ports[i] = (px, py, z);
        }

        // Nerve fibers: doubled curved cables from each port to its hub.
        let focus_hub = focus_cat;
        for hub in 0..COUNT {
            let port = self.map[hub];
            let (ax, ay, _) = ports[port];
            let (hx, hy) = input.hubs[hub];
            let on = focus_hub == Some(hub) || input.state == AssistantState::Thinking;
            let mut col = if on {
                COLORS[hub]
            } else {
                mix(ICE, COLORS[hub], 0.3)
            };
            if error {
                col = mix(col, RED, 0.5);
            }
            let base = if on { 0.55 } else { 0.16 };
            let flow = (t * if input.state == AssistantState::Tool {
                -9.0
            } else {
                7.0
            }) as i32;
            for bend in [0.1f32, 0.16] {
                let n = (((hx - ax).abs() + (hy - ay).abs()) * 1.1) as usize;
                let n = n.max(8);
                for s in 0..=n {
                    let (px, py) = bez(
                        ax,
                        ay,
                        hx,
                        hy,
                        bend + (t * 1.3 + hub as f32).sin() * 0.02,
                        s as f32 / n as f32,
                    );
                    let lit = on && ((s as i32 + flow).rem_euclid(10)) < 3;
                    canvas.dot(px, py, col, if lit { 1.0 } else { base });
                }
            }
        }
        // Signal pulses travelling along the fibers.
        for f in &self.fibers {
            let hub = self.hub_of_port(f.port);
            let (ax, ay, _) = ports[f.port];
            let (hx, hy) = input.hubs[hub];
            let col = mix(COLORS[hub], WHITE, 0.4);
            for k in 0..5 {
                let tt = clamp(f.t - f.dir * k as f32 * 0.04, 0.0, 1.0);
                let (px, py) = bez(ax, ay, hx, hy, 0.13, tt);
                canvas.disc(px, py, 1.2, col, 1.0 - k as f32 * 0.18);
            }
        }

        // Collar, shoulders, bow tie and monocle chain.
        let neck = rot.fwd(0.0, -1.38, 0.15);
        let (nx, ny) = {
            let q = 2.4 / (3.2 - neck[2]);
            let half = self.hr as f32 / 2.0;
            let col =
                self.c0 as f32 + neck[0] * 0.4 * q * half / ASPECT + self.hc as f32 / 2.0 - 0.5;
            let row = self.r0 as f32 + half - (neck[1] - OY) * q * half - 0.5;
            ((col + self.shift as f32) * 2.0, row * 4.0)
        };
        canvas.line(
            nx - 6.0 * hs,
            ny - 2.0 * hs,
            nx - 28.0 * hs,
            ny + 10.0 * hs,
            SUIT,
            0.55,
        );
        canvas.line(
            nx + 6.0 * hs,
            ny - 2.0 * hs,
            nx + 28.0 * hs,
            ny + 10.0 * hs,
            SUIT,
            0.55,
        );
        canvas.line(
            nx - 6.0 * hs,
            ny - 2.0 * hs,
            nx - 2.0 * hs,
            ny + 6.0 * hs,
            SUIT,
            0.7,
        );
        canvas.line(
            nx + 6.0 * hs,
            ny - 2.0 * hs,
            nx + 2.0 * hs,
            ny + 6.0 * hs,
            SUIT,
            0.7,
        );
        canvas.line(
            nx - 28.0 * hs,
            ny + 10.0 * hs,
            nx - 70.0 * hs,
            ny + 20.0 * hs,
            SUIT,
            0.35,
        );
        canvas.line(
            nx + 28.0 * hs,
            ny + 10.0 * hs,
            nx + 70.0 * hs,
            ny + 20.0 * hs,
            SUIT,
            0.35,
        );
        let bow = mix(state_color, WHITE, 0.15);
        for s in [-1.0f32, 1.0] {
            for y in -3..=3 {
                canvas.line(
                    nx + s * 2.0,
                    ny + 3.0 * hs,
                    nx + s * 11.0 * hs,
                    ny + (3.0 + y as f32) * hs,
                    bow,
                    0.9,
                );
            }
        }
        for a in -1..=1 {
            for b in 2..=4 {
                canvas.dot(nx + a as f32, ny + b as f32 * hs, WHITE, 1.0);
            }
        }
        let mono = rot.fwd(0.36, 0.05, 0.72);
        let (mc, mr) = self.cell_pos(mono[0], mono[1], mono[2]);
        if mono[2] > -0.1 {
            let (sx, sy) = (mc as f32 * 2.0 + 1.0, mr as f32 * 4.0 + 2.0);
            let (ex, ey) = (nx + 16.0 * hs, ny + 4.0 * hs);
            for s in (0..=40).step_by(2) {
                let tt = s as f32 / 40.0;
                canvas.dot(
                    sx + (ex - sx) * tt + (tt * PI).sin() * 6.0,
                    sy + (ey - sy) * tt + (tt * PI).sin() * 10.0,
                    GOLD,
                    0.75,
                );
            }
        }

        // The head itself as overlay glyphs.
        let base = mix(
            if error {
                [255.0, 185.0, 185.0]
            } else {
                [205.0, 225.0, 238.0]
            },
            state_color,
            self.glow * 0.45,
        );
        let flicker = if rng.chance(0.025) { 0.5 } else { 1.0 };
        if assemble < 0.02 {
            return;
        }
        for cell in &self.cells {
            if assemble < 1.0 {
                let h = crate::rng::hash_f32(u64::from(cell.c) * 131 + u64::from(cell.r), 5);
                if h > assemble {
                    // Not assembled yet: flickering noise instead of the surface.
                    if rng.chance(0.5) {
                        let ch = *rng.pick(&['▓', '▒', '░', '#', '%', '&', '/', '\\', '┼', '╳']);
                        canvas.put(
                            self.c0 + i32::from(cell.c),
                            self.r0 + i32::from(cell.r),
                            ch,
                            mix(ICE, state_color, 0.4),
                            0.55,
                        );
                    }
                    continue;
                }
            }
            let idx = ((cell.lum * RAMP.len() as f32) as usize).min(RAMP.len() - 1);
            let ch = RAMP[idx] as char;
            let col = if cell.gold {
                mix(GOLD, WHITE, cell.lum * 0.4)
            } else {
                mix(
                    base,
                    state_color,
                    (cell.rim * 0.85 + self.glow * 0.2).min(1.0),
                )
            };
            let i = if cell.gold {
                1.0
            } else {
                0.45 + 0.55 * cell.lum
            } * flicker;
            canvas.put(
                self.c0 + cell.c as i32 + self.shift,
                self.r0 + cell.r as i32,
                ch,
                col,
                i,
            );
        }

        // Ports.
        for i in 0..COUNT {
            let hub = self.hub_of_port(i);
            let (px, py, z) = ports[i];
            if z > 0.02 {
                let on = focus_hub == Some(hub) || input.state == AssistantState::Thinking;
                let base = if on {
                    COLORS[hub]
                } else {
                    mix(ICE, COLORS[hub], 0.4)
                };
                let col = mix(base, WHITE, self.port_flash[i]);
                let ch = if self.port_flash[i] > 0.3 {
                    '◆'
                } else {
                    '◈'
                };
                canvas.put((px / 2.0) as i32, (py / 4.0) as i32, ch, col, 1.0);
            }
        }

        // Eyes.
        let blink = self.blink_timer < 0.0;
        for ex in [-0.24f32, 0.24] {
            let p = rot.fwd(ex, 0.16, 0.66);
            if p[2] > 0.2 {
                let (c, r) = self.cell_pos(p[0], p[1], p[2]);
                let glyph = if blink {
                    '─'
                } else if error {
                    '✕'
                } else if ex > 0.0 {
                    '◉'
                } else {
                    '●'
                };
                let col = if error {
                    RED
                } else {
                    mix(state_color, WHITE, 0.55)
                };
                canvas.put(c, r, glyph, col, 1.0);
            }
        }
        if rng.chance(0.02) && mono[2] > 0.0 {
            canvas.put(mc - 1, mr - 1, '✦', WHITE, 1.0);
        }
        let _ = t;
    }
}

impl Default for Head {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdf_inside_negative_outside_positive() {
        let e = Expr::CALM;
        assert!(sdf(0.0, 0.1, 0.0, &e).0 < 0.0);
        assert!(sdf(3.0, 0.0, 0.0, &e).0 > 0.0);
    }

    #[test]
    fn raymarch_hits_the_face() {
        let mut h = Head::new();
        h.layout(112, 48);
        h.raymarch();
        assert!(h.cells.len() > 200, "got {}", h.cells.len());
    }

    #[test]
    fn rotation_roundtrip() {
        let r = Rot::new(0.4, -0.2, 0.1);
        let p = r.fwd(0.3, 0.2, 0.5);
        let q = r.inv(p[0], p[1], p[2]);
        assert!(
            (q[0] - 0.3).abs() < 1e-4 && (q[1] - 0.2).abs() < 1e-4 && (q[2] - 0.5).abs() < 1e-4
        );
    }
}
