//! The landscape behind the launcher's pages: hills, a meadow with daisies, clouds and a gust of wind, all of it
//! formulas (sums of sines, circles, curved blades). Its size doesn't follow the window: a wider window shows more of
//! it, a narrower one less. It is cut into upright strips drawn at the screen's own pixels: the hills once, the meadow
//! again only where the wind or the mouse moves it. A cloud is drawn once and then only shifted, by parts of a pixel;
//! they go in turn, two at a moment: all at once, and nearly the whole window would have to be drawn again.
//! The hills and the clouds are taken from ready svg files (`prepared`), as the owner chose; the debug panel can have
//! them drawn by formulas instead.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{CloudSpot, Landscape, MainWindow, Scenery};

type Rgb = [f32; 3];

/// Everything below is in logical pixels; `scale` turns them into the screen's.
const GROUND: f32 = 280.0;
/// The hills repeat after this many: a svg can't go on for ever.
const PERIOD: f32 = 3360.0;
/// A strip of the hills and one of the meadow. Both divide into whole pixels at the scales of Windows.
const HILLS: f32 = 480.0;
const STRIP: f32 = 240.0;
/// The meadow starts this far below the top of the ground: nothing moves higher.
const MEADOW: f32 = 70.0;
/// Enough strips for the widest screen; those out of the window are never drawn.
const STRIPS: usize = 32;

/// The gust: how fast its front goes, where it starts, the length its shape is counted in.
const WIND_SPEED: f32 = 330.0;
const WIND_START: f32 = 225.0;
const WIND_LENGTH: f32 = 900.0;

/// The grass bends in points this far apart, the blades between them follow both.
const NODE: f32 = 12.0;
const FLOWER: f32 = 34.0;
/// How far the wind slants a flower and how much it turns it, both about its heart. The mouse only sways it: `Stalk`.
const SLANT: f32 = 0.36;
const TURN: f32 = 0.16;
/// How near the mouse has to pass.
const REACH: f32 = 44.0;

/// The sky repeats after this many, and is ready for the widest screen.
const SKY: f32 = 1700.0;
const SKIES: usize = 3;
/// The height of the sky in a window of the usual size, where every cloud floats just as high as it is written below.
const USUAL_SKY: f32 = 360.0;
/// The clouds: kind, size, how high over the ground, how much a taller window lifts it (a near one more than a far
/// one), pixels a second, where in the sky it starts.
const CLOUDS: [(i32, f32, f32, f32, f32, f32); 12] = [
    (0, 168.0, 24.0, 0.10, 5.0, 0.06),
    (1, 236.0, 118.0, 0.24, 8.0, 0.34),
    (2, 132.0, 62.0, 0.08, 4.0, 0.55),
    (3, 204.0, 212.0, 0.18, 6.5, 0.13),
    (1, 150.0, 176.0, 0.10, 4.6, 0.80),
    (2, 248.0, 330.0, 0.24, 8.4, 0.62),
    (0, 188.0, 430.0, 0.14, 5.6, 0.30),
    (3, 160.0, 540.0, 0.10, 4.4, 0.02),
    (1, 256.0, 640.0, 0.22, 7.8, 0.48),
    (2, 196.0, 780.0, 0.14, 6.0, 0.18),
    (0, 240.0, 930.0, 0.20, 7.0, 0.70),
    (3, 210.0, 1100.0, 0.16, 6.2, 0.40),
];
const FLAT: f32 = 0.42;
fn rgb(color: Color) -> Rgb {
    [color.red() as f32, color.green() as f32, color.blue() as f32]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// A fixed «random» number 0 … 1 for a place in the picture: the same flowers grow in the same places every time.
fn chance(seed: u32) -> f32 {
    let mut n = seed.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    (n ^ (n >> 15)) as f32 / u32::MAX as f32
}

/// A picture of a part of the landscape: `left`, `top` is its corner there, everything is given in the landscape's
/// logical pixels.
struct Canvas {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    width: usize,
    left: f32,
    top: f32,
    scale: f32,
    /// What is drawn is slanted: each place goes aside by as much as it is above the second number times the first.
    slant: [f32; 2],
}

impl Canvas {
    fn new(left: f32, top: f32, width: f32, height: f32, scale: f32) -> Option<Self> {
        let (columns, rows) = ((width * scale).round() as i64, (height * scale).round() as i64);
        if !(1..=16384).contains(&columns) || !(1..=16384).contains(&rows) {
            return None;
        }
        // Zeroed: transparent.
        let buffer = SharedPixelBuffer::new(columns as u32, rows as u32);
        Some(Self { buffer, width: columns as usize, left, top, scale, slant: [0.0; 2] })
    }

    fn image(self) -> Image {
        Image::from_rgba8_premultiplied(self.buffer)
    }

    /// The pixels between two places, cut by the edges of the picture.
    fn span(&self, from: f32, to: f32, corner: f32, size: usize) -> Range<usize> {
        let pixel = |at: f32| ((at - corner) * self.scale).clamp(0.0, size as f32);
        let (from, to) = (pixel(from).floor() as usize, pixel(to).ceil() as usize);
        from..to.max(from)
    }

    /// Draws a shape inside a box. `distance` tells how deep inside the shape a place is.
    fn shape(&mut self, x: [f32; 2], y: [f32; 2], color: Rgb, alpha: f32, distance: impl Fn(f32, f32) -> f32) {
        let edge = 1.0 / self.scale;
        let rows = self.span(y[0] - edge, y[1] + edge, self.top, self.buffer.height() as usize);
        let (width, left, top, scale) = (self.width, self.left, self.top, self.scale);
        for row in rows {
            let y = top + (row as f32 + 0.5) * edge;
            let aside = self.slant[0] * (self.slant[1] - y);
            let columns = self.span(x[0] + aside - edge, x[1] + aside + edge, left, width);
            let pixels = &mut self.buffer.make_mut_slice()[row * width + columns.start..row * width + columns.end];
            for (column, pixel) in columns.zip(pixels) {
                let cover = distance(left + (column as f32 + 0.5) * edge - aside, y) * scale + 0.5;
                if cover > 0.0 {
                    blend(pixel, color, cover.min(1.0) * alpha);
                }
            }
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb) {
        self.shape([cx - radius, cx + radius], [cy - radius, cy + radius], color, 1.0, |x, y| radius - (x - cx).hypot(y - cy));
    }

    /// An ellipse turned by `angle`, its half axes `long` and `short`.
    fn petal(&mut self, cx: f32, cy: f32, [long, short]: [f32; 2], angle: f32, color: Rgb, alpha: f32) {
        let (sin, cos) = angle.sin_cos();
        let reach = long.max(short);
        self.shape([cx - reach, cx + reach], [cy - reach, cy + reach], color, alpha, |x, y| {
            let (dx, dy) = (x - cx, y - cy);
            let (u, v) = ((dx * cos + dy * sin) / long, (dy * cos - dx * sin) / short);
            (1.0 - u.hypot(v)) * short
        });
    }

    fn line(&mut self, a: [f32; 2], b: [f32; 2], width: f32, color: Rgb, alpha: f32) {
        let half = width / 2.0;
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = (dx * dx + dy * dy).max(1e-6);
        let span = |p: f32, q: f32| [p.min(q) - half, p.max(q) + half];
        self.shape(span(a[0], b[0]), span(a[1], b[1]), color, alpha, |x, y| {
            let t = (((x - a[0]) * dx + (y - a[1]) * dy) / length).clamp(0.0, 1.0);
            half - (x - a[0] - dx * t).hypot(y - a[1] - dy * t)
        });
    }
}

fn blend(pixel: &mut Rgba8Pixel, color: Rgb, alpha: f32) {
    let rest = 1.0 - alpha;
    let over = |below: u8, value: f32| (below as f32 * rest + value * alpha + 0.5) as u8;
    *pixel = Rgba8Pixel {
        r: over(pixel.r, color[0]),
        g: over(pixel.g, color[1]),
        b: over(pixel.b, color[2]),
        a: over(pixel.a, 255.0),
    };
}

/// The crest of a hill at `x`: how far below the top of the ground it is.
fn crest(layer: usize, x: f32) -> f32 {
    let shape = |x: f32| {
        let wave = |length: f32, shift: f32| (x / length * std::f32::consts::TAU + shift).sin();
        match layer {
            0 => 0.17 + 0.085 * wave(2.3, 0.4) + 0.05 * wave(1.07, 2.1) + 0.012 * wave(0.41, 0.9),
            1 => 0.42 + 0.075 * wave(1.9, 3.4) + 0.040 * wave(0.83, 0.7),
            _ => 0.66 + 0.060 * wave(2.7, 1.2) + 0.028 * wave(1.13, 4.0),
        }
    };
    let x = x.rem_euclid(PERIOD);
    // The last part turns into the beginning: the hills go on without a step.
    const JOIN: f32 = 600.0;
    let turn = ((x - (PERIOD - JOIN)) / JOIN).clamp(0.0, 1.0);
    let turn = turn * turn * (3.0 - 2.0 * turn);
    let here = shape(x / GROUND);
    (here + (shape((x - PERIOD) / GROUND) - here) * turn) * GROUND
}

/// A strip of the three hills, the nearest in front.
fn hills(index: usize, scale: f32, colors: &Scenery) -> Image {
    let left = index as f32 * HILLS;
    let Some(mut canvas) = Canvas::new(left, 0.0, HILLS, GROUND, scale) else { return Image::default() };
    let layers = [rgb(colors.far), rgb(colors.middle), rgb(colors.near)];
    // A hill fades into the haze at its foot.
    const SHADES: usize = 128;
    const FOOT: f32 = 0.45 * GROUND;
    let shades: [[Rgba8Pixel; SHADES]; 3] = std::array::from_fn(|layer| {
        let next = if layer < 2 { mix(layers[layer], layers[0], 0.55) } else { layers[1] };
        std::array::from_fn(|step| {
            let mut pixel = Rgba8Pixel::default();
            blend(&mut pixel, mix(layers[layer], next, step as f32 / (SHADES - 1) as f32 * 0.5), 1.0);
            pixel
        })
    });
    let per_row = (SHADES - 1) as f32 / (scale * FOOT);
    let width = canvas.width;
    let tops: Vec<[f32; 3]> = (0..width).map(|x| std::array::from_fn(|layer| crest(layer, left + (x as f32 + 0.5) / scale) * scale)).collect();
    for (y, row) in canvas.buffer.make_mut_slice().chunks_exact_mut(width).enumerate() {
        let y = y as f32;
        for (pixel, tops) in row.iter_mut().zip(&tops) {
            for layer in 0..3 {
                let below = y - tops[layer];
                // The next hill covers this one whole.
                if below <= -1.0 || (layer < 2 && y > tops[layer + 1]) {
                    continue;
                }
                let shade = shades[layer][((below.max(0.0) * per_row) as usize).min(SHADES - 1)];
                if below >= 0.0 {
                    *pixel = shade;
                } else {
                    blend(pixel, [shade.r as f32, shade.g as f32, shade.b as f32], below + 1.0);
                }
            }
        }
    }
    canvas.image()
}

/// The shape of a cloud: circles standing on a flat bottom, the lower part in the shade. How much of each pixel the
/// cloud covers and how much of that is light: the colors change with every moment of a theme's change, the shape stays.
struct Shape {
    size: [u32; 2],
    cover: Vec<[u8; 2]>,
}

fn cloud(width: f32, height: f32, scale: f32, kind: u32) -> Option<Shape> {
    let canvas = Canvas::new(0.0, 0.0, width, height, scale)?;
    let (w, h) = (width, height);
    let margin = 1.0 / scale;
    let puffs: Vec<[f32; 3]> = (0..5)
        .map(|i| {
            let at = (i as f32 + 0.5) / 5.0;
            // The middle puffs are the tallest.
            let radius = h * (0.15 + 0.18 * (at * std::f32::consts::PI).sin() * (0.75 + 0.5 * chance(kind * 7 + i)));
            let edge = radius + margin;
            [(w * at).clamp(edge, (w - edge).max(edge)), h * 0.80 - radius * (0.6 + 0.35 * chance(kind * 13 + i)), radius]
        })
        .collect();
    let bottom = [h * 0.16 + margin, w - h * 0.16 - margin, h * 0.80, h * 0.16];
    let inside = |x: f32, y: f32| {
        let base = bottom[3] - (x - x.clamp(bottom[0], bottom[1].max(bottom[0]))).hypot(y - bottom[2]);
        puffs.iter().map(|[cx, cy, radius]| radius - (x - cx).hypot(y - cy)).fold(base, f32::max)
    };
    // The light part: the same cloud, a little higher and only where the cloud itself is.
    let lift = h * 0.13;
    let size = [canvas.buffer.width(), canvas.buffer.height()];
    let part = |distance: f32| ((distance * scale + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
    let cover = (0..size[1])
        .flat_map(|row| (0..size[0]).map(move |column| ((column as f32 + 0.5) / scale, (row as f32 + 0.5) / scale)))
        .map(|(x, y)| {
            let here = inside(x, y);
            // Outside there is nothing to look closer at.
            if here * scale <= -0.5 { [0, 0] } else { [part(here), part(inside(x + lift * 0.4, y + lift))] }
        })
        .collect();
    Some(Shape { size, cover })
}

impl Shape {
    fn paint(&self, color: Color, shade: Color) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(self.size[0], self.size[1]);
        let mixed: Vec<Rgb> = (0..=255).map(|light| mix(rgb(shade), rgb(color), light as f32 / 255.0)).collect();
        for (pixel, &[cover, light]) in buffer.make_mut_slice().iter_mut().zip(&self.cover) {
            if cover > 0 {
                blend(pixel, mixed[light as usize], cover as f32 / 255.0);
            }
        }
        buffer
    }
}

/// The top of a cloud `above` the ground, in a sky `sky` high.
fn cloud_top(above: f32, size: f32, lift: f32, sky: f32) -> f32 {
    (sky - above - size * FLAT - (sky - USUAL_SKY) * lift).round()
}

/// Where a cloud of the sky number `turn` is, in quarters of a pixel.
fn cloud_quarter(index: usize, seconds: f32, pixels: f32) -> i32 {
    let (_, size, _, _, speed, from) = CLOUDS[index % CLOUDS.len()];
    let turn = (index / CLOUDS.len()) as f32;
    let way = (from * SKY + seconds * speed).rem_euclid(SKY) - size - 4.0;
    ((turn * SKY + way) * pixels * 4.0).floor() as i32
}

/// The same picture a part of a pixel to the right: two pixels share each edge.
fn shifted(picture: &SharedPixelBuffer<Rgba8Pixel>, by: f32) -> SharedPixelBuffer<Rgba8Pixel> {
    let part = (by.clamp(0.0, 1.0) * 256.0).round() as u32;
    if part == 0 {
        return picture.clone();
    }
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(picture.width(), picture.height());
    let width = picture.width() as usize;
    for (from, to) in picture.as_slice().chunks_exact(width).zip(out.make_mut_slice().chunks_exact_mut(width)) {
        let mut before = Rgba8Pixel::default();
        for (&here, target) in from.iter().zip(to) {
            if here.a | before.a != 0 {
                let part = |before: u8, here: u8| ((before as u32 * part + here as u32 * (256 - part) + 128) >> 8) as u8;
                *target = Rgba8Pixel { r: part(before.r, here.r), g: part(before.g, here.g), b: part(before.b, here.b), a: part(before.a, here.a) };
            }
            before = here;
        }
    }
    out
}

/// How far a place is from the way between two others.
fn beside([x, y]: [f32; 2], from: [f32; 2], to: [f32; 2]) -> f32 {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let t = (((x - from[0]) * dx + (y - from[1]) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    (x - from[0] - dx * t).hypot(y - from[1] - dy * t)
}

/// How far the wind bends what stands at `x`, about -0.3 … 1: a front runs from left to right, behind it everything
/// swings to rest. `time`: seconds since it began.
fn bend(time: f32, x: f32) -> f32 {
    let behind = (time * WIND_SPEED - WIND_START - x) / WIND_LENGTH;
    let push = (-((behind - 0.08) / 0.15).powi(2)).exp();
    let swing = if behind > 0.0 { 0.35 * (-5.0 * behind).exp() * (behind * 34.0).sin() * (behind * 12.0).min(1.0) } else { 0.0 };
    push + swing
}

/// Something the mouse has pushed: it sways and comes to rest.
#[derive(Clone, Copy, Default)]
struct Spring {
    at: f32,
    speed: f32,
}

impl Spring {
    fn step(&mut self, seconds: f32) {
        // About one and a half swings a second, each a third of the one before.
        const STIFF: f32 = 90.0;
        const DAMP: f32 = 4.2;
        self.speed -= (self.at * STIFF + self.speed * DAMP) * seconds;
        self.at = (self.at + self.speed * seconds).clamp(-1.3, 1.3);
        if self.at.abs() < 0.004 && self.speed.abs() < 0.04 {
            *self = Self::default();
        }
    }

    fn rests(&self) -> bool {
        self.at == 0.0 && self.speed == 0.0
    }
}

/// A flower and the mouse: it stands on a long soft stalk that isn't seen. A hand going past takes the head along, a hand
/// beside it moves it aside; let go, the head sways slowly to rest on a flat arc, each flower at a pace of its own. It is
/// only carried and turned a little, never bent.
#[derive(Clone, Copy, Default)]
struct Stalk {
    /// Where the hand holds the head, where the head is, how fast it goes. Pixels from its place.
    hand: [f32; 2],
    at: [f32; 2],
    speed: [f32; 2],
}

impl Stalk {
    /// `toward`: where the hand would have the head now. `pace`: about 1.
    fn step(&mut self, toward: [f32; 2], pace: f32, seconds: f32) {
        // The hand takes softly and lets go more softly still.
        const TAKES: f32 = 0.05;
        const LETS: f32 = 0.16;
        // One swing in 0.9 seconds, each a third of the one before.
        const STIFF: f32 = 48.0;
        const DAMP: f32 = 2.5;
        let far = |p: [f32; 2]| p[0].hypot(p[1]);
        let part = 1.0 - (-seconds / if far(toward) > far(self.hand) { TAKES } else { LETS }).exp();
        for axis in 0..2 {
            self.hand[axis] += (toward[axis] - self.hand[axis]) * part;
            self.speed[axis] += ((self.hand[axis] - self.at[axis]) * STIFF * pace * pace - self.speed[axis] * DAMP * pace) * seconds;
            self.at[axis] += self.speed[axis] * seconds;
        }
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        if near(self.hand, toward) < 0.05 && near(self.at, toward) < 0.05 && far(self.speed) < 0.5 {
            *self = Self { hand: toward, at: toward, speed: [0.0; 2] };
        }
    }

    fn rests(&self) -> bool {
        self.speed == [0.0; 2] && self.at == self.hand
    }

    /// How far the head is from its place and how much it is turned: the stalk is as long as ever, so aside is also down.
    fn sway(&self) -> ([f32; 2], f32) {
        const LONG: f32 = 26.0;
        let [x, y] = self.at;
        ([x, y * 0.45 + x * x / (2.0 * LONG)], x / LONG * 0.55)
    }
}

/// A flower: its place, the depth on the hill 0 … 1, its size.
fn flower(index: u32) -> ([f32; 2], f32, f32) {
    let depth = chance(index * 11 + 500).powf(1.4);
    let x = (index as f32 + 0.15 + 0.7 * chance(index * 11 + 501)) * FLOWER;
    let y = crest(2, x) + 5.0 + depth * 0.25 * GROUND;
    ([x, y], depth, (0.8 + 0.8 * depth) * (0.8 + 0.4 * chance(index * 11 + 502)))
}

/// What moves on the nearest hill.
struct Meadow {
    /// How wide the window is, and the moment of the last step, seconds.
    width: f32,
    now: Option<f32>,
    /// Seconds since the gust began.
    gust: Option<f32>,
    grass: Vec<Spring>,
    /// The flowers and where they stand.
    flowers: Vec<(Stalk, [f32; 2])>,
    /// Where the mouse was last, from the top of the ground.
    mouse: Option<[f32; 2]>,
    /// Where it was at the last step, and how fast it goes, evened out: its word comes unevenly.
    stepped: Option<[f32; 2]>,
    sweep: [f32; 2],
}

impl Meadow {
    fn new() -> Self {
        let across = STRIP * STRIPS as f32;
        Self {
            width: 0.0,
            now: None,
            gust: None,
            grass: vec![Spring::default(); (across / NODE) as usize + 2],
            flowers: (0..(across / FLOWER) as u32 + 1).map(|index| (Stalk::default(), flower(index).0)).collect(),
            mouse: None,
            stepped: None,
            sweep: [0.0; 2],
        }
    }

    /// The mouse goes past: what is near its way is pushed along it. `true`: something moves now.
    fn passed(&mut self, to: Option<[f32; 2]>) -> bool {
        let from = std::mem::replace(&mut self.mouse, to);
        let (Some(from), Some(to)) = (from, to) else {
            // The flowers it held go back.
            return from.is_some() && self.flowers.iter().any(|(stalk, _)| stalk.at != [0.0; 2]);
        };
        let flowers = from != to && self.flowers.iter().any(|(stalk, place)| stalk.at != [0.0; 2] || beside(*place, from, to) < REACH * 1.6);
        let push = ((to[0] - from[0]) / 26.0).clamp(-1.0, 1.0) * 7.0;
        if push.abs() < 0.05 {
            return flowers;
        }
        let near = |x: f32, y: f32| {
            let distance = beside([x, y], from, to) / REACH;
            (-distance * distance).exp()
        };
        let mut moves = false;
        let (left, right) = (from[0].min(to[0]) - REACH * 2.0, from[0].max(to[0]) + REACH * 2.0);
        let mut touch = |springs: &mut [Spring], step: f32, place: &dyn Fn(usize) -> [f32; 2]| {
            let first = ((left / step).max(0.0) as usize).min(springs.len());
            let last = ((right / step).max(0.0) as usize + 1).clamp(first, springs.len());
            for (index, spring) in springs[first..last].iter_mut().enumerate() {
                let [x, y] = place(first + index);
                let push = push * near(x, y);
                if push.abs() > 0.05 {
                    spring.speed = (spring.speed + push).clamp(-13.0, 13.0);
                    moves = true;
                }
            }
        };
        touch(&mut self.grass, NODE, &|index| [index as f32 * NODE, crest(2, index as f32 * NODE) - 6.0]);
        moves || flowers
    }

    /// The flowers go on by so many seconds, each one's place that moves is given to `mark`.
    fn sway(&mut self, seconds: f32, mut mark: impl FnMut(f32)) {
        let was = std::mem::replace(&mut self.stepped, self.mouse);
        let (from, to) = match (was, self.mouse) {
            (Some(from), Some(to)) => (from, to),
            (_, to) => (to.unwrap_or_default(), to.unwrap_or_default()),
        };
        let part = 1.0 - (-seconds / 0.07).exp();
        for axis in 0..2 {
            self.sweep[axis] += ((to[axis] - from[axis]) / seconds.max(1e-3) - self.sweep[axis]) * part;
        }
        // However fast it goes, it takes a flower no farther than so many pixels.
        const FARTHEST: f32 = 15.0;
        let fast = self.sweep[0].hypot(self.sweep[1]);
        let along = self.sweep.map(|speed| speed / (fast + 420.0) * FARTHEST);
        let held = self.mouse.is_some();
        for (index, (stalk, place)) in self.flowers.iter_mut().enumerate() {
            let distance = beside(*place, from, to);
            let mut toward = [0.0; 2];
            if held && distance < REACH * 2.0 {
                let close = (-(distance / REACH).powi(2)).exp();
                // Aside from the hand; right under it there is no side.
                let away = [place[0] - to[0], place[1] - to[1]];
                let apart = away[0].hypot(away[1]) + 10.0;
                toward = std::array::from_fn(|axis| close * (along[axis] + away[axis] / apart * 4.5));
            }
            if stalk.rests() && (stalk.at[0] - toward[0]).hypot(stalk.at[1] - toward[1]) < 0.05 {
                continue;
            }
            let pace = 0.85 + 0.3 * chance(index as u32 * 11 + 509);
            stalk.step(toward, pace, seconds / 2.0);
            stalk.step(toward, pace, seconds / 2.0);
            mark(place[0]);
        }
    }

    /// Everything goes on to the moment `now`. The strips to be drawn again; none — all is calm.
    fn step(&mut self, now: f32) -> Vec<usize> {
        let seconds = self.now.replace(now).map_or(1.0 / 60.0, |before| (now - before).clamp(0.0, 0.05));
        let mut moved = [false; STRIPS];
        let mut mark = |from: f32, to: f32| {
            let first = (from / STRIP).max(0.0) as usize;
            moved.iter_mut().take((to / STRIP).max(-1.0).floor() as usize + 1).skip(first).for_each(|strip| *strip = true);
        };
        for (index, spring) in self.grass.iter_mut().enumerate().filter(|(_, spring)| !spring.rests()) {
            // Two short steps are steadier than a long one.
            spring.step(seconds / 2.0);
            spring.step(seconds / 2.0);
            mark(index as f32 * NODE - NODE - 24.0, index as f32 * NODE + NODE + 24.0);
        }
        self.sway(seconds, |x| mark(x - 36.0, x + 36.0));
        if let Some(time) = self.gust {
            let time = time + seconds;
            let head = time * WIND_SPEED - WIND_START;
            self.gust = Some(time).filter(|_| head < self.width + WIND_LENGTH * 1.1);
            if head > -WIND_LENGTH {
                mark((head - WIND_LENGTH * 1.2).max(0.0), head + WIND_LENGTH * 0.4);
            }
        }
        let shown = (self.width / STRIP).ceil() as usize;
        (0..shown.min(STRIPS)).filter(|&index| moved[index]).collect()
    }

    fn calm(&self) -> bool {
        self.gust.is_none() && self.grass.iter().all(Spring::rests) && self.flowers.iter().all(|(stalk, _)| stalk.rests())
    }

    fn stop(&mut self) {
        // The way made meanwhile isn't made in one step.
        (self.now, self.stepped, self.sweep) = (None, None, [0.0; 2]);
    }

    /// How the bell of the updates rings when the gust comes to it: its turn in degrees, by how many of them it blurs,
    /// how much larger it is.
    fn ring(&self) -> [f32; 3] {
        let Some(after) = self.gust.map(|time| time - (WIND_START + BELL) / WIND_SPEED + 0.3).filter(|after| *after > 0.0) else { return [0.0; 3] };
        // It begins and ends softly; the wind stays longer than the bell rings.
        const LASTS: f32 = 3.8;
        let strength = |after: f32| {
            let begins = (after / 0.28).clamp(0.0, 1.0);
            begins * begins * (3.0 - 2.0 * begins) * (-after / 1.1).exp() * (1.0 - after / LASTS).clamp(0.0, 1.0).sqrt()
        };
        let swing = |after: f32| (after / 0.055).sin();
        let turn = |after: f32| 28.0 * strength(after) * swing(after);
        // What an eye or a film would see of it in a moment.
        const SHUTTER: f32 = 0.011;
        [turn(after), turn(after) - turn((after - SHUTTER).max(0.0)), 0.2 * strength(after) * swing(after).powi(2)]
    }

    fn wind(&self, x: f32) -> f32 {
        self.gust.map_or(0.0, |time| bend(time, x))
    }

    fn grass_bend(&self, x: f32) -> f32 {
        let at = (x / NODE).clamp(0.0, (self.grass.len() - 2) as f32);
        let (index, part) = (at as usize, at.fract());
        self.wind(x) + self.grass[index].at * (1.0 - part) + self.grass[index + 1].at * part
    }

    /// A strip of the meadow: the grass along the crest and the flowers below it.
    fn strip(&self, index: usize, scale: f32, colors: &Scenery) -> Image {
        let left = index as f32 * STRIP;
        let right = left + STRIP;
        let Some(mut canvas) = Canvas::new(left, MEADOW, STRIP, GROUND - MEADOW, scale) else { return Image::default() };
        self.draw_grass(&mut canvas, left, right, rgb(colors.near), rgb(colors.grass));

        let petals = [rgb(colors.petal1), rgb(colors.petal2), rgb(colors.petal3)];
        let heart = rgb(colors.heart);
        // The far ones first; those lower on the hill are nearer and larger.
        let first = ((left - 40.0) / FLOWER).max(0.0) as u32;
        let last = (((right + 40.0) / FLOWER) as u32).min(self.flowers.len() as u32 - 1);
        let mut flowers: Vec<_> = (first..=last).map(|index| (index, flower(index))).collect();
        flowers.sort_by(|a, b| a.1.1.total_cmp(&b.1.1));
        for (index, ([x, y], _, size)) in flowers {
            let lean = self.wind(x).clamp(-1.3, 1.3);
            let (aside, turned) = self.flowers[index as usize].0.sway();
            let (x, y) = (x + aside[0], y + aside[1]);
            canvas.slant = [lean * SLANT, y];
            let color = petals[(chance(index * 11 + 505) * 2.999) as usize];
            let turn = chance(index * 11 + 507) * 6.0 + lean * TURN + turned;
            for k in 0..6 {
                let angle = turn + k as f32 / 6.0 * std::f32::consts::TAU;
                let (sin, cos) = angle.sin_cos();
                canvas.petal(x + cos * 3.1 * size, y + sin * 3.1 * size, [2.9 * size, 1.75 * size], angle, color, 1.0);
            }
            canvas.disc(x, y, 1.9 * size, heart);
        }
        canvas.slant = [0.0; 2];

        if let Some(time) = self.gust {
            breeze(&mut canvas, petals, rgb(colors.breeze), time * WIND_SPEED - WIND_START, left, right);
        }
        canvas.image()
    }

    /// One outline of grass over the outline of the hill: blades so close that nothing shows between their feet. At the
    /// foot it has the color of the hill.
    fn draw_grass(&self, canvas: &mut Canvas, left: f32, right: f32, hill: Rgb, tip: Rgb) {
        const STEP: f32 = 4.0;
        let edge = 1.0 / canvas.scale;
        let (width, rows) = (canvas.width, canvas.buffer.height() as usize);
        let first = ((left - 30.0) / STEP).max(0.0) as u32;
        for index in first..((right + 30.0) / STEP) as u32 {
            let x = (index as f32 + 0.6 * chance(index * 3 + 1)) * STEP;
            let ground = crest(2, x);
            // Higher and lower places, and every blade a little different.
            let place = x / 47.0;
            let tuft = chance(place as u32 + 7000) * (1.0 - place.fract()) + chance(place as u32 + 7001) * place.fract();
            let tall = (4.5 + 10.0 * tuft) * (0.55 + 0.75 * chance(index * 3 + 2));
            let lean = ((chance(index * 3 + 3) - 0.5) * 0.9 + self.grass_bend(x) * 1.05).clamp(-1.5, 1.5);
            let half = 3.2 + 0.8 * chance(index * 3 + 4);
            let height = tall * (1.0 - 0.22 * lean.abs());
            // Rows from the tip down to a little under the crest.
            let from = canvas.span(ground - height - edge, ground + 4.0, canvas.top, rows);
            for row in from {
                let y = canvas.top + (row as f32 + 0.5) * edge;
                let up = ((ground - y) / height).clamp(0.0, 1.0);
                // Straight at the foot, curved to the side at the tip; it narrows evenly to a point.
                let middle = x + lean * tall * up * up * 0.8;
                let half = half * (1.0 - up).powf(0.8) + 0.12;
                let columns = canvas.span(middle - half - edge, middle + half + edge, canvas.left, width);
                let end = ((y - (ground - height)) * canvas.scale + 0.5).clamp(0.0, 1.0);
                let color = mix(hill, tip, up);
                let line = row * width;
                let (left, scale) = (canvas.left, canvas.scale);
                for (column, pixel) in columns.clone().zip(&mut canvas.buffer.make_mut_slice()[line + columns.start..line + columns.end]) {
                    let cover = (half - (left + (column as f32 + 0.5) * edge - middle).abs()) * scale + 0.5;
                    if cover > 0.0 {
                        blend(pixel, color, cover.min(1.0) * end);
                    }
                }
            }
        }
    }
}

/// The gust itself: a few thin curved lines and the petals it carries. `head`: where its front is.
fn breeze(canvas: &mut Canvas, petals: [Rgb; 3], breeze: Rgb, head: f32, left: f32, right: f32) {
    for i in 0..3u32 {
        let length = 150.0 + 90.0 * i as f32;
        let level = MEADOW + 14.0 + 30.0 * i as f32;
        let start = head - i as f32 * 130.0;
        if start < left - 10.0 || start - length > right + 10.0 {
            continue;
        }
        let path = |s: f32| {
            let x = start - length * (1.0 - s);
            [x, level + (x / 95.0 + i as f32 * 1.9).sin() * 7.0]
        };
        const STEPS: u32 = 22;
        for step in 0..STEPS {
            let (a, b) = (step as f32 / STEPS as f32, (step + 1) as f32 / STEPS as f32);
            // Thin at both ends.
            let alpha = (a * std::f32::consts::PI).sin().max(0.0) * 0.55;
            canvas.line(path(a), path(b), 1.5, breeze, alpha);
        }
    }
    for i in 0..9u32 {
        let x = head - chance(i + 900) * 380.0 - 10.0;
        if x < left - 10.0 || x > right + 10.0 {
            continue;
        }
        let phase = x / 70.0 + i as f32 * 2.4;
        let y = MEADOW + 25.0 + 105.0 * chance(i + 930) + phase.sin() * 13.0;
        let size = 0.8 + 0.6 * chance(i + 960);
        let edge = (x / 60.0).clamp(0.0, 1.0);
        canvas.petal(x, y, [3.4 * size, (0.7 + 1.1 * (phase * 0.7).cos().abs()) * size], phase, petals[i as usize % 3], edge * 0.95);
    }
}

/// The hills and the clouds from the svg files of `assets\landscape`. The colors of the theme take the place of those in
/// the `<style>` of a file; a file becomes a picture once, not at every redraw.
mod prepared {
    use super::*;

    const HILLS_FILE: &str = include_str!("../assets/landscape/hills.svg");
    const CLOUDS: [&str; 4] = [
        include_str!("../assets/landscape/cloud-1.svg"),
        include_str!("../assets/landscape/cloud-2.svg"),
        include_str!("../assets/landscape/cloud-3.svg"),
        include_str!("../assets/landscape/cloud-4.svg"),
    ];

    fn picture(file: &str, view: [f32; 4], size: [f32; 2], colors: &[(&str, Color)]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        let body = &file[file.find("<svg")?..];
        let body = &body[body.find('>')? + 1..];
        let after_style = body.find("</style>").map_or(body, |at| &body[at + "</style>".len()..]);
        let style: String =
            colors.iter().map(|(class, color)| format!(".{class}{{color:#{:02x}{:02x}{:02x}}}", color.red(), color.green(), color.blue())).collect();
        let [x, y, w, h] = view;
        let text = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {w} {h}" width="{}" height="{}" preserveAspectRatio="none"><style>{style}</style>{after_style}"#,
            size[0].round(),
            size[1].round()
        );
        Image::load_from_svg_data(text.as_bytes()).ok()?.to_rgba8_premultiplied()
    }

    pub fn hills(index: usize, scale: f32, colors: &Scenery) -> Option<Image> {
        let left = (index as f32 * HILLS).rem_euclid(PERIOD);
        let colors = [("far", colors.far), ("middle", colors.middle), ("near", colors.near)];
        picture(HILLS_FILE, [left, 0.0, HILLS, GROUND], [HILLS * scale, GROUND * scale], &colors).map(Image::from_rgba8_premultiplied)
    }

    pub fn cloud(width: f32, height: f32, scale: f32, kind: u32, color: Color, shade: Color) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        let file = CLOUDS[kind as usize % CLOUDS.len()];
        picture(file, [0.0, 0.0, 200.0, 84.0], [width * scale, height * scale], &[("light", color), ("shade", shade)])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_files_look_like_the_formulas() {
            let color = |v: u8| Color::from_rgb_u8(v, v, v);
            let colors = Scenery { far: color(90), middle: color(120), near: color(200), ..Default::default() };
            for index in [0, 3, 6] {
                let (drawn, file) = (super::super::hills(index, 1.0, &colors), hills(index, 1.0, &colors).unwrap());
                let (drawn, file) = (drawn.to_rgba8_premultiplied().unwrap(), file.to_rgba8_premultiplied().unwrap());
                assert_eq!((drawn.width(), drawn.height()), (file.width(), file.height()));
                let apart = drawn.as_slice().iter().zip(file.as_slice()).filter(|(a, b)| a.r.abs_diff(b.r) > 12 || a.a.abs_diff(b.a) > 60).count();
                assert!(apart < drawn.as_slice().len() / 200, "{index}: {apart}");
            }
            for kind in 0..4 {
                let cloud = cloud(200.0, 84.0, 1.5, kind, color(250), color(200)).unwrap();
                assert_eq!((cloud.width(), cloud.height()), (300, 126));
                assert!(cloud.as_slice().iter().any(|pixel| pixel.r == 250) && cloud.as_slice().iter().any(|pixel| pixel.r == 200));
            }
        }
    }
}

/// A cloud as it was drawn, and in what colors.
struct Drawn {
    shape: Option<Shape>,
    colors: [u32; 3],
    picture: SharedPixelBuffer<Rgba8Pixel>,
}

/// Keeps the landscape moving; tells it about the mouse.
pub struct Mover {
    ui: slint::Weak<MainWindow>,
    meadow: Rc<RefCell<Meadow>>,
}

impl Mover {
    /// The mouse is at this place of the window, or has left it.
    pub fn mouse(&self, at: Option<slint::LogicalPosition>) {
        let Some(window) = self.ui.upgrade() else { return };
        let landscape = window.global::<Landscape>();
        if !landscape.get_alive() {
            return;
        }
        let [left, top, width, height] = crate::app_theme::frame_area(&window);
        let mut meadow = self.meadow.borrow_mut();
        meadow.width = width;
        if meadow.passed(at.map(|at| [at.x - left, at.y - top - (height - GROUND)])) {
            landscape.set_moving(true);
        }
    }
}

/// Where the bell of the updates hangs, from the left edge.
const BELL: f32 = 40.0;

/// The bell, drawn once much larger; its turns are taken from there, by any part of a pixel.
struct Bell {
    solid: bool,
    pixels: usize,
    /// How much of each place the bell covers, `FINE` places to a pixel each way.
    cover: Vec<u8>,
}

impl Bell {
    const FINE: usize = 4;
    /// The picture and the icon in the middle of it: turned, the bell reaches over the edges of the icon.
    const VIEW: f32 = 40.0;
    /// It hangs by its top.
    const HANGS: [f32; 2] = [20.0, 11.0];

    /// Filled when it is switched on.
    fn new(solid: bool, pixels: usize) -> Option<Self> {
        const FILE: &str = include_str!("../assets/bell.svg");
        let side = pixels * Self::FINE;
        let text = FILE
            .replacen(r#"width="24" height="24" viewBox="0 0 24 24" fill="none""#, &format!(r#"width="{side}" height="{side}" viewBox="-8 -8 40 40" fill="{}""#, if solid { "#000" } else { "none" }), 1)
            .replace("currentColor", "#000");
        let drawn = Image::load_from_svg_data(text.as_bytes()).ok()?.to_rgba8_premultiplied()?;
        let cover: Vec<u8> = drawn.as_slice().iter().map(|pixel| pixel.a).collect();
        (cover.len() == side * side).then_some(Self { solid, pixels, cover })
    }

    fn turned(&self, turn: f32, blur: f32, hop: f32) -> Image {
        let side = self.pixels * Self::FINE;
        let unit = side as f32 / Self::VIEW;
        let hangs = Self::HANGS.map(|at| at * unit);
        let moments = if blur.abs() < 0.4 { 1 } else { 5 };
        let turns: Vec<(f32, f32)> = (0..moments)
            .map(|moment| {
                let (sin, cos) = (turn - blur * moment as f32 / moments as f32).to_radians().sin_cos();
                (sin / (1.0 + hop), cos / (1.0 + hop))
            })
            .collect();
        let all = (moments * Self::FINE * Self::FINE) as u32;
        let mut picture = SharedPixelBuffer::<Rgba8Pixel>::new(self.pixels as u32, self.pixels as u32);
        for (index, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
            let (column, row) = (index % self.pixels * Self::FINE, index / self.pixels * Self::FINE);
            let mut sum = 0;
            for fine in 0..Self::FINE * Self::FINE {
                let x = (column + fine % Self::FINE) as f32 + 0.5 - hangs[0];
                let y = (row + fine / Self::FINE) as f32 + 0.5 - hangs[1];
                for &(sin, cos) in &turns {
                    let (u, v) = (x * cos + y * sin + hangs[0], y * cos - x * sin + hangs[1]);
                    if u >= 0.0 && v >= 0.0 && u < side as f32 && v < side as f32 {
                        sum += self.cover[v as usize * side + u as usize] as u32;
                    }
                }
            }
            let part = (sum / all) as u8;
            *pixel = Rgba8Pixel { r: part, g: part, b: part, a: part };
        }
        Image::from_rgba8_premultiplied(picture)
    }
}

pub fn connect(window: &MainWindow) -> Mover {
    let landscape = window.global::<Landscape>();
    let meadow = Rc::new(RefCell::new(Meadow::new()));
    let prepared = Rc::new(Cell::new(false));
    landscape.set_prepared(true);
    let bells: RefCell<Vec<Bell>> = RefCell::default();
    landscape.on_bell(move |turn, blur, hop, solid, pixels| {
        let pixels = pixels.clamp(1, 512) as usize;
        let mut bells = bells.borrow_mut();
        if !bells.iter().any(|bell| bell.solid == solid && bell.pixels == pixels) {
            // Those of another scale of the screen are of no use.
            bells.retain(|bell| bell.pixels == pixels);
            bells.extend(Bell::new(solid, pixels));
        }
        bells.iter().find(|bell| bell.solid == solid && bell.pixels == pixels).map(|bell| bell.turned(turn, blur, hop)).unwrap_or_default()
    });
    landscape.set_ground_height(GROUND);
    landscape.set_hills_width(HILLS);
    landscape.set_strip_width(STRIP);
    landscape.set_strip_top(MEADOW);
    let strips = Rc::new(VecModel::from(vec![0; STRIPS]));
    landscape.set_strips(ModelRc::from(strips.clone()));

    let from_files = prepared.clone();
    landscape.on_hills(move |index, scale, colors, prepared| {
        from_files.set(prepared);
        if prepared {
            return prepared::hills(index.max(0) as usize, scale, &colors).unwrap_or_default();
        }
        hills(index.max(0) as usize, scale, &colors)
    });
    let state = meadow.clone();
    landscape.on_meadow(move |index, scale, colors, _| state.borrow().strip(index.max(0) as usize, scale, &colors));

    // The same cloud in another part of a wide sky is the same picture.
    let drawn: RefCell<HashMap<(i32, i32, i32), Drawn>> = RefCell::default();
    landscape.on_cloud(move |kind, width, height, scale, quarter, color, shade, prepared| {
        let mut drawn = drawn.borrow_mut();
        let place = (kind, (width * scale).round() as i32, (height * scale).round() as i32);
        let colors = [color.as_argb_encoded(), shade.as_argb_encoded(), prepared as u32];
        if drawn.get(&place).is_none_or(|cloud| cloud.colors != colors) {
            let old = drawn.remove(&place);
            let ready = if prepared { prepared::cloud(width, height, scale, kind.max(0) as u32, color, shade) } else { None };
            let (shape, picture) = match ready {
                Some(picture) => (None, picture),
                None => {
                    let Some(shape) = old.and_then(|old| old.shape).or_else(|| cloud(width, height, scale, kind.max(0) as u32)) else { return Image::default() };
                    let picture = shape.paint(color, shade);
                    (Some(shape), picture)
                }
            };
            // The window went to a screen of another scale: the pictures for the old one are of no use.
            if drawn.len() > CLOUDS.len() * 2 {
                drawn.clear();
            }
            drawn.insert(place, Drawn { shape, colors, picture });
        }
        Image::from_rgba8_premultiplied(shifted(&drawn[&place].picture, quarter.rem_euclid(4) as f32 / 4.0))
    });
    landscape.on_cloud_top(cloud_top);
    let spots: Vec<CloudSpot> = (0..CLOUDS.len() * SKIES)
        .map(|index| {
            let (kind, size, above, lift, ..) = CLOUDS[index % CLOUDS.len()];
            CloudSpot { kind, size, height: size * FLAT, above, lift, quarter: cloud_quarter(index, landscape.get_seconds(), 1.0) }
        })
        .collect();
    let spots = Rc::new(VecModel::from(spots));
    landscape.set_clouds(ModelRc::from(spots.clone()));
    let weak = window.as_weak();
    landscape.on_drift(move |seconds| {
        let Some(window) = weak.upgrade() else { return };
        let [_, _, width, height] = crate::app_theme::frame_area(&window);
        let pixels = window.global::<crate::Theme>().get_scale_factor();
        // Those behind most of all go first; the ones out of the window wait.
        let mut late: Vec<(i32, usize, i32)> = Vec::new();
        for (index, spot) in spots.iter().enumerate() {
            let quarter = cloud_quarter(index, seconds, pixels);
            let left = quarter as f32 / 4.0 / pixels;
            let top = cloud_top(spot.above, spot.size, spot.lift, height - GROUND);
            // Back at the beginning of its sky: it is seen neither there nor here.
            let begins = quarter < spot.quarter;
            if begins || (left < width && left + spot.size > 0.0 && top + spot.height > 0.0) {
                late.push(((quarter - spot.quarter).abs(), index, quarter));
            }
        }
        late.sort_unstable_by(|a, b| b.cmp(a));
        // The renderer keeps three areas to be drawn again; with a fourth it joins far ones. The moving meadow is one, a
        // cloud that steps to the next pixel is two.
        let at_once = if window.global::<Landscape>().get_moving() { 1 } else { 2 };
        for &(_, index, quarter) in late.iter().take(at_once).filter(|(behind, ..)| *behind > 0) {
            if let Some(spot) = spots.row_data(index) {
                spots.set_row_data(index, CloudSpot { quarter, ..spot });
            }
        }
    });

    let (weak, state) = (window.as_weak(), meadow.clone());
    landscape.on_blow(move || {
        if let Some(window) = weak.upgrade() {
            state.borrow_mut().gust.get_or_insert(0.0);
            window.global::<Landscape>().set_moving(true);
        }
    });
    let (weak, state) = (window.as_weak(), meadow.clone());
    landscape.on_step(move |now| {
        let Some(window) = weak.upgrade() else { return };
        let mut meadow = state.borrow_mut();
        meadow.width = crate::app_theme::frame_area(&window)[2];
        let moved = meadow.step(now as f32 / 1000.0);
        let calm = meadow.calm();
        let [turn, blur, hop] = if calm { [0.0; 3] } else { meadow.ring() };
        let landscape = window.global::<Landscape>();
        landscape.set_bell_turn(turn);
        landscape.set_bell_blur(blur);
        landscape.set_bell_hop(hop);
        if calm {
            meadow.stop();
        }
        drop(meadow);
        for index in moved {
            strips.set_row_data(index, strips.row_data(index).unwrap_or_default().wrapping_add(1));
        }
        if calm {
            window.global::<Landscape>().set_moving(false);
        }
    });
    Mover { ui: window.as_weak(), meadow }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(v: u8) -> Color {
        Color::from_rgb_u8(v, v, v)
    }

    #[test]
    fn a_gust_begins_and_ends_calm() {
        let mut meadow = Meadow::new();
        meadow.width = 1920.0;
        meadow.gust = Some(0.0);
        let mut most = [0.0f32; 4];
        let mut now = 0.0;
        while !meadow.calm() {
            now += 1.0 / 60.0;
            meadow.step(now);
            for (most, x) in most.iter_mut().zip([0.0, 400.0, 1200.0, 1900.0]) {
                let bend = meadow.wind(x);
                assert!(now > 0.1 || bend.abs() < 0.2, "{x}: starts with a jump");
                *most = most.max(bend);
            }
            assert!(now < 20.0);
        }
        assert!(most.iter().all(|&most| most > 0.8), "the wind passes by without touching: {most:?}");
        // The last picture with wind is almost the still one.
        assert!((0..1920).all(|x| bend(now, x as f32).abs() < 0.02));
    }

    #[test]
    fn the_mouse_bends_what_it_passes() {
        let mut meadow = Meadow::new();
        meadow.width = 900.0;
        let y = crest(2, 500.0) - 6.0;
        assert!(!meadow.passed(Some([470.0, y])));
        assert!(meadow.passed(Some([500.0, y])));
        let strips = meadow.step(0.016);
        assert_eq!(strips, [1, 2]);
        for frame in 2..8 {
            meadow.step(frame as f32 * 0.016);
        }
        assert!(meadow.grass_bend(500.0) > 0.2, "{}", meadow.grass_bend(500.0));
        // Far from its way nothing stirs.
        assert_eq!(meadow.grass_bend(800.0), 0.0);
        // Slowly it all comes to rest.
        let mut frame = 8;
        while !meadow.calm() {
            meadow.step(frame as f32 * 0.016);
            assert!(meadow.grass_bend(500.0).abs() <= 1.3);
            frame += 1;
            assert!(frame < 400);
        }
        // The flowers it held go back.
        meadow.passed(None);
        while !meadow.calm() || frame < 900 {
            meadow.step(frame as f32 * 0.016);
            frame += 1;
        }
        // High in the sky, or standing still, the mouse touches nothing.
        meadow.passed(Some([300.0, -200.0]));
        assert!(!meadow.passed(Some([340.0, -200.0])));
        meadow.passed(None);
        meadow.passed(Some([300.0, y]));
        assert!(!meadow.passed(Some([300.0, y])));
    }

    /// A hand takes a flower along, softly, and lets it sway to rest; beside a hand that stands still it only moves aside.
    #[test]
    fn a_flower_sways_after_the_mouse() {
        let mut meadow = Meadow::new();
        meadow.width = 900.0;
        let place = meadow.flowers[12].1;
        let mut was = 0.0f32;
        let (mut most, mut back, mut now) = (0.0f32, 0.0f32, 0.0);
        for frame in 0..400 {
            let x = place[0] - 120.0 + frame as f32 * 12.0;
            if frame <= 20 {
                meadow.passed(Some([x, place[1] - 8.0]));
            } else if frame == 21 {
                assert!(meadow.passed(None), "nothing lets the flower go");
            }
            now += 0.016;
            meadow.step(now);
            let ([aside, down], turned) = meadow.flowers[12].0.sway();
            assert!((aside - was).abs() < 2.5, "{frame}: a jerk of {}", aside - was);
            assert!(aside.abs() < 16.0 && down.abs() < 8.0 && turned.abs() < 0.35, "{frame}: {aside} {down} {turned}");
            (was, most, back) = (aside, most.max(aside), back.min(aside));
        }
        assert!(most > 3.0 && back < -0.5, "{most} {back}");
        assert!(meadow.calm() && meadow.flowers[12].0.at == [0.0; 2]);

        meadow.passed(Some([place[0] - 21.0, place[1]]));
        meadow.passed(Some([place[0] - 20.0, place[1]]));
        for _ in 0..400 {
            now += 0.016;
            meadow.step(now);
        }
        let aside = meadow.flowers[12].0.at[0];
        assert!(meadow.calm() && (1.0..5.0).contains(&aside), "{aside}");
    }

    /// It rings without a jump between two pictures, begins and ends hanging straight.
    #[test]
    fn the_bell_rings_smoothly() {
        let mut meadow = Meadow::new();
        let (mut was, mut most) = (0.0f32, 0.0f32);
        for step in 0..6000 {
            meadow.gust = Some(step as f32 / 1000.0);
            let [turn, _, hop] = meadow.ring();
            assert!((turn - was).abs() < 0.6 && (0.0..=0.2).contains(&hop), "{step}: {was} {turn} {hop}");
            (was, most) = (turn, most.max(turn.abs()));
        }
        assert!(was == 0.0 && most > 15.0, "{was} {most}");
        let bell = Bell::new(false, 40).unwrap();
        let picture = bell.turned(28.0, 5.0, 0.2).to_rgba8_premultiplied().unwrap();
        let edge = |index: usize| index < 40 || index >= 40 * 39 || index % 40 == 0 || index % 40 == 39;
        assert!(picture.as_slice().iter().any(|pixel| pixel.a > 200));
        assert!(picture.as_slice().iter().enumerate().all(|(index, pixel)| !edge(index) || pixel.a == 0), "the bell is cut off");
    }

    /// The outline of the grass goes on from one strip to the next, and no gap opens over the hill, however it is bent.
    #[test]
    fn the_grass_is_one_outline() {
        let colors = Scenery { near: gray(200), grass: gray(200), petal1: gray(200), petal2: gray(200), petal3: gray(200), heart: gray(200), ..Default::default() };
        for time in [None, Some(1.6), Some(2.4)] {
            let mut meadow = Meadow::new();
            meadow.gust = time;
            for index in 0..4 {
                let picture = meadow.strip(index, 1.0, &colors).to_rgba8_premultiplied().unwrap();
                let width = picture.width() as usize;
                for column in 0..width {
                    let ground = crest(2, index as f32 * STRIP + column as f32 + 0.5) - MEADOW;
                    let pixel = picture.as_slice()[(ground as usize) * width + column];
                    assert!(pixel.a > 150, "{time:?} {index} {column}: {}", pixel.a);
                }
            }
        }
    }

    /// The lower edge of a slanted shape stays, the upper one moves, and it is as wide as before.
    #[test]
    fn a_slanted_shape_stands_on_its_lower_edge() {
        let mut canvas = Canvas::new(0.0, 0.0, 60.0, 20.0, 1.0).unwrap();
        canvas.slant = [0.5, 20.0];
        canvas.shape([10.0, 20.0], [0.0, 20.0], [255.0; 3], 1.0, |x, _| 5.0 - (x - 15.0).abs());
        let row = |row: usize| {
            let pixels = &canvas.buffer.as_slice()[row * 60..(row + 1) * 60];
            (pixels.iter().position(|pixel| pixel.a > 127), pixels.iter().filter(|pixel| pixel.a > 127).count())
        };
        assert_eq!((row(19), row(0)), ((Some(10), 10), (Some(20), 10)));
    }

    #[test]
    fn clouds_keep_inside_their_picture() {
        for kind in 0..6 {
            let buffer = cloud(200.0, 84.0, 1.0, kind).unwrap().paint(gray(255), gray(200));
            let (width, height) = (buffer.width() as usize, buffer.height() as usize);
            let edge = |index: usize| index < width || index >= width * (height - 1) || index % width == 0 || index % width == width - 1;
            assert!(buffer.as_slice().iter().enumerate().all(|(index, pixel)| !edge(index) || pixel.a == 0), "{kind}: cut off");
        }
    }

    /// A taller window opens more sky; the clouds rise with it, but less than it does.
    #[test]
    fn a_taller_sky_lifts_the_clouds() {
        for (_, size, above, lift, ..) in CLOUDS {
            let over = |sky: f32| sky - cloud_top(above, size, lift, sky) - size * FLAT;
            assert!((over(USUAL_SKY) - above).abs() <= 0.5);
            assert!(over(900.0) > over(USUAL_SKY) + 30.0 && cloud_top(above, size, lift, 900.0) > cloud_top(above, size, lift, USUAL_SKY));
        }
        // They go to the right and come back out of sight.
        for index in 0..CLOUDS.len() * SKIES {
            let start = (index / CLOUDS.len()) as i32 * SKY as i32;
            for second in 0..700 {
                let left = cloud_quarter(index, second as f32, 1.0) / 4 - start;
                assert!(left as f32 >= -CLOUDS[index % CLOUDS.len()].1 - 5.0 && (left as f32) < SKY);
            }
        }
    }

    #[test]
    fn a_shift_moves_a_part_of_each_pixel() {
        let mut picture = SharedPixelBuffer::<Rgba8Pixel>::new(4, 1);
        picture.make_mut_slice()[1] = Rgba8Pixel { r: 200, g: 100, b: 0, a: 200 };
        assert_eq!(shifted(&picture, 0.0).as_slice(), picture.as_slice());
        let moved = shifted(&picture, 0.25);
        let alpha: Vec<u8> = moved.as_slice().iter().map(|pixel| pixel.a).collect();
        assert_eq!(alpha, [0, 150, 50, 0]);
    }

    #[test]
    fn hills_stand_one_behind_another_and_go_on() {
        for x in 0..PERIOD as usize {
            let x = x as f32;
            assert!(crest(0, x) > 0.0 && crest(0, x) < crest(1, x) && crest(1, x) < crest(2, x) && crest(2, x) < 0.8 * GROUND, "{x}");
            assert!((crest(2, x) - crest(2, x + 1.0)).abs() < 1.0, "{x}: a step");
        }
        // The grass and what the wind carries has its place over the crest.
        assert!((0..PERIOD as usize).all(|x| crest(2, x as f32) - 22.0 > MEADOW));
    }

    #[test]
    fn an_empty_window_draws_nothing() {
        assert!(cloud(0.0, 0.0, 1.0, 0).is_none());
    }
}
