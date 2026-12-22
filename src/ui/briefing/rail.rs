use super::*;
use Station::*;

const SIGNAL: u32 = 0xd64016;
const HEIGHT: f32 = 74.;
const START: f32 = 0.135;
const STOPS: [f32; 3] = [0.545, 0.665, 0.785];
const END: f32 = 0.862;

pub(super) fn headings(at_base: bool) -> Div {
    let columns = if at_base {
        ["REVISION", "COMMIT UTC", "CHECKS"]
    } else {
        ["CHECKS", "REVIEW", "APPROVAL"]
    };
    let mut bar = div()
        .relative()
        .h(px(26.))
        .flex_none()
        .border_t_1()
        .border_color(rgb(INK));
    for (x, name, center) in [
        (0., "CHECKOUT", false),
        (START, "LATEST CHANGE", false),
        (STOPS[0] - 0.06, columns[0], true),
        (STOPS[1] - 0.06, columns[1], true),
        (STOPS[2] - 0.06, columns[2], true),
        (END + 0.02, "INSPECT", false),
    ] {
        bar = bar.child(
            label(name, MUTED)
                .absolute()
                .top(px(9.))
                .left(relative(x))
                .w(relative(0.12))
                .when(center, |d| d.text_center()),
        );
    }
    bar
}

pub(super) fn lane(
    index: usize,
    count: usize,
    gates: [Station; 3],
    blocked: bool,
    base: Option<&crate::brief::Change>,
) -> Div {
    let gates = if base.is_some() {
        [Skip(""), Skip(""), gates[0]]
    } else {
        gates
    };
    // The lines share a margin, not an origin event. Fan out in groups so
    // long lists don't draw distant tracks across the whole scroll region.
    let group = (count - index / 6 * 6).min(6);
    let offset = ((group - 1) as f32 * 0.5 - (index % 6) as f32) * (HEIGHT - 14.);
    let mut line = div().relative().h(px(HEIGHT)).w_full().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let at = |x: f32, y: f32| bounds.origin + point(px(x), px(49. + y));
                let disk = |win: &mut Window, x: f32, r: f32, color| {
                    win.paint_quad(
                        fill(
                            Bounds::new(at(x - r, -r), size(px(2. * r), px(2. * r))),
                            rgb(color),
                        )
                        .corner_radii(px(r)),
                    );
                };
                let stop = gates.iter().position(|s| matches!(s, Hold(_)));
                let color = if blocked { SIGNAL } else { INK };
                let end = w * END;
                let mut path = PathBuilder::stroke(px(9.));
                path.move_to(at(0., offset));
                path.cubic_bezier_to(at(w * 0.127, 0.), at(w * 0.075, offset), at(w * 0.052, 0.));
                path.line_to(at(stop.map_or(end, |i| w * STOPS[i]), 0.));
                if let Ok(p) = path.build() {
                    window.paint_path(p, rgb(color));
                }
                if let Some(i) = stop {
                    let mut gap = PathBuilder::stroke(px(3.));
                    let mut x = w * STOPS[i] + 18.;
                    while x < end {
                        gap.move_to(at(x, 4.));
                        gap.line_to(at(x + 7., -4.));
                        x += 9.;
                    }
                    if let Ok(p) = gap.build() {
                        window.paint_path(p, rgb(RULE));
                    }
                }
                let end_hold = (blocked && stop.is_none()).then_some((Hold("Blocked"), END));
                for (s, x) in gates.into_iter().zip(STOPS).chain(end_hold) {
                    let x = w * x;
                    match s {
                        Hold(_) => {
                            disk(window, x, 16., PAPER);
                            disk(window, x, 14., SIGNAL);
                            for d in [-5., 2.] {
                                window.paint_quad(fill(
                                    Bounds::new(at(x + d, -6.), size(px(3.), px(12.))),
                                    rgb(PAPER),
                                ));
                            }
                        }
                        Pass(_) => {
                            disk(window, x, 12., INK);
                            disk(window, x, 9., PAPER);
                            let mut tick = PathBuilder::stroke(px(2.4));
                            tick.move_to(at(x - 5., 0.));
                            tick.line_to(at(x - 1., 4.));
                            tick.line_to(at(x + 5., -4.));
                            if let Ok(p) = tick.build() {
                                window.paint_path(p, rgb(INK));
                            }
                        }
                        Unknown(_) => {
                            disk(window, x, 9., MUTED);
                            disk(window, x, 6., PAPER);
                        }
                        Skip(_) => {}
                    }
                }
            },
        )
        .absolute()
        .size_full(),
    );
    for (i, (gate, x)) in gates.into_iter().zip(STOPS).enumerate() {
        let (text, color) = match gate {
            Pass(s) => (s, INK),
            Hold(s) => (s, RUST),
            Skip(s) | Unknown(s) => (s, MUTED),
        };
        let text = match (i, base) {
            (0, Some(c)) => crate::event::short(&c.id),
            (1, Some(c)) => &c.stamp,
            _ => text,
        };
        line = line.child(
            label(text.to_owned(), color)
                .text_size(px(13.))
                .absolute()
                .left(relative(x - 0.06))
                .w(relative(0.12))
                .top(px(10.))
                .text_center(),
        );
    }
    line
}
