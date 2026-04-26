use embedded_graphics::{prelude::Point, primitives::Rectangle};
use micromath::F32Ext;

const EARTH_RADIUS_M: f32 = 6_371_000.0;
const HAVERSINE_THRESHOLD_DM: u32 = 10_000;

#[derive(Clone, Copy)]
pub struct TrackPoint {
    pub lat_e7: i32,
    pub lon_e7: i32,
    pub speed_kmh_tenths: u16,
}

pub struct TrackState<const MAX: usize> {
    pub points: [TrackPoint; MAX],
    pub len: usize,
    pub bounds: Option<(i32, i32, i32, i32)>,
    pub input_count: u32,
    pub compressed_count: u32,
    pub changed: bool,
}

pub struct RawTrackState<const MAX: usize> {
    pub points: [TrackPoint; MAX],
    pub len: usize,
    pub overflowed: bool,
}

pub struct TrackRenderCache {
    pub bounds: Option<(i32, i32, i32, i32)>,
    pub rendered_len: usize,
    pub last_screen: Option<Point>,
    pub valid: bool,
}

impl TrackRenderCache {
    pub fn new() -> Self {
        Self {
            bounds: None,
            rendered_len: 0,
            last_screen: None,
            valid: false,
        }
    }

    pub fn invalidate(&mut self) {
        self.bounds = None;
        self.rendered_len = 0;
        self.last_screen = None;
        self.valid = false;
    }
}

impl<const MAX: usize> TrackState<MAX> {
    pub fn new() -> Self {
        Self {
            points: [TrackPoint {
                lat_e7: 0,
                lon_e7: 0,
                speed_kmh_tenths: 0,
            }; MAX],
            len: 0,
            bounds: None,
            input_count: 0,
            compressed_count: 0,
            changed: true,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.bounds = None;
        self.input_count = 0;
        self.compressed_count = 0;
        self.changed = true;
    }

    pub fn push(&mut self, point: TrackPoint, target_points: usize, merge_distance_px: i32) {
        self.input_count = self.input_count.wrapping_add(1);
        self.points[self.len] = point;
        self.len += 1;
        self.include_bounds(point);

        if self.len >= 2 {
            let bounds = self.padded_bounds().unwrap_or((0, 1, 0, 1));
            let previous = map_track_point_to_frame(self.points[self.len - 2], bounds);
            let next = map_track_point_to_frame(self.points[self.len - 1], bounds);
            if pixel_distance_sq(previous, next) <= merge_distance_px * merge_distance_px {
                self.points[self.len - 2] = point;
                self.len -= 1;
                self.recompute_bounds();
                self.compressed_count = self.compressed_count.wrapping_add(1);
            }
        }

        if self.len > target_points {
            self.compress_vw_screen(target_points);
        }

        self.changed = true;
    }

    pub fn rebuild_from_raw<const RAW_MAX: usize>(
        &mut self,
        raw: &RawTrackState<RAW_MAX>,
        target_points: usize,
        merge_distance_px: i32,
    ) {
        self.clear();
        if raw.len == 0 {
            return;
        }

        let bounds = raw.padded_bounds().unwrap_or((0, 1, 0, 1));
        self.input_count = raw.len as u32;

        for &point in raw.iter() {
            if self.len >= MAX {
                self.compressed_count = self.compressed_count.wrapping_add(1);
                continue;
            }
            self.points[self.len] = point;
            self.len += 1;

            if self.len >= 2 {
                let previous = map_track_point_to_frame(self.points[self.len - 2], bounds);
                let next = map_track_point_to_frame(self.points[self.len - 1], bounds);
                if pixel_distance_sq(previous, next) <= merge_distance_px * merge_distance_px {
                    self.points[self.len - 2] = point;
                    self.len -= 1;
                    self.compressed_count = self.compressed_count.wrapping_add(1);
                }
            }
        }

        self.bounds = Some(bounds);
        if self.len > target_points {
            self.compress_vw_screen_with_bounds(bounds, target_points);
        } else {
            self.recompute_bounds();
        }
        self.changed = true;
    }

    pub fn padded_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let (mut min_lat, mut max_lat, mut min_lon, mut max_lon) = self.bounds?;
        if min_lat == max_lat {
            min_lat -= 10;
            max_lat += 10;
        }
        if min_lon == max_lon {
            min_lon -= 10;
            max_lon += 10;
        }
        Some((min_lat, max_lat, min_lon, max_lon))
    }

    fn compress_vw_screen(&mut self, target_points: usize) {
        if self.len <= target_points {
            return;
        }
        let bounds = self.padded_bounds().unwrap_or((0, 1, 0, 1));
        self.compress_vw_screen_with_bounds(bounds, target_points);
    }

    fn compress_vw_screen_with_bounds(
        &mut self,
        bounds: (i32, i32, i32, i32),
        target_points: usize,
    ) {
        if self.len <= target_points {
            return;
        }

        let mut keep = [false; MAX];
        keep[..self.len].fill(true);
        let mut live = self.len;

        while live > target_points {
            let mut best_index = None;
            let mut best_area = i64::MAX;

            for index in 1..self.len.saturating_sub(1) {
                if !keep[index] {
                    continue;
                }
                let prev = previous_kept_index(&keep, index);
                let next = next_kept_index(&keep, index, self.len);
                let (Some(prev), Some(next)) = (prev, next) else {
                    continue;
                };

                let prev = map_track_point_to_frame(self.points[prev], bounds);
                let current = map_track_point_to_frame(self.points[index], bounds);
                let next = map_track_point_to_frame(self.points[next], bounds);
                let area = pixel_triangle_area_twice(prev, current, next);
                if area < best_area {
                    best_area = area;
                    best_index = Some(index);
                }
            }

            let Some(index) = best_index else {
                break;
            };
            keep[index] = false;
            live -= 1;
            self.compressed_count = self.compressed_count.wrapping_add(1);
        }

        let mut write = 0usize;
        for read in 0..self.len {
            if !keep[read] {
                continue;
            }
            self.points[write] = self.points[read];
            write += 1;
        }
        self.len = write;
        self.recompute_bounds();
    }

    fn include_bounds(&mut self, point: TrackPoint) {
        self.bounds = Some(match self.bounds {
            Some((min_lat, max_lat, min_lon, max_lon)) => (
                min_lat.min(point.lat_e7),
                max_lat.max(point.lat_e7),
                min_lon.min(point.lon_e7),
                max_lon.max(point.lon_e7),
            ),
            None => (point.lat_e7, point.lat_e7, point.lon_e7, point.lon_e7),
        });
    }

    fn recompute_bounds(&mut self) {
        self.bounds = None;
        for index in 0..self.len {
            self.include_bounds(self.points[index]);
        }
    }
}

impl<const MAX: usize> RawTrackState<MAX> {
    pub fn new() -> Self {
        Self {
            points: [TrackPoint {
                lat_e7: 0,
                lon_e7: 0,
                speed_kmh_tenths: 0,
            }; MAX],
            len: 0,
            overflowed: false,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.overflowed = false;
    }

    pub fn push(&mut self, point: TrackPoint) {
        if self.len >= MAX {
            self.overflowed = true;
            return;
        }
        self.points[self.len] = point;
        self.len += 1;
    }

    pub fn iter(&self) -> core::slice::Iter<'_, TrackPoint> {
        self.points[..self.len].iter()
    }

    pub fn padded_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let mut iter = self.iter();
        let first = *iter.next()?;
        let mut min_lat = first.lat_e7;
        let mut max_lat = first.lat_e7;
        let mut min_lon = first.lon_e7;
        let mut max_lon = first.lon_e7;
        for point in iter {
            min_lat = min_lat.min(point.lat_e7);
            max_lat = max_lat.max(point.lat_e7);
            min_lon = min_lon.min(point.lon_e7);
            max_lon = max_lon.max(point.lon_e7);
        }
        if min_lat == max_lat {
            min_lat -= 10;
            max_lat += 10;
        }
        if min_lon == max_lon {
            min_lon -= 10;
            max_lon += 10;
        }
        Some((min_lat, max_lat, min_lon, max_lon))
    }
}

pub fn map_track_point(point: TrackPoint, bounds: (i32, i32, i32, i32), top_left: Point) -> Point {
    let relative = map_track_point_to_frame(point, bounds);
    Point::new(relative.x + top_left.x, relative.y + top_left.y)
}

pub fn map_track_point_to_frame(point: TrackPoint, bounds: (i32, i32, i32, i32)) -> Point {
    map_track_point_into_rect(
        point,
        bounds,
        Rectangle::new(
            Point::new(0, 0),
            embedded_graphics::prelude::Size::new(204, 68),
        ),
    )
}

pub fn map_track_point_into_rect(
    point: TrackPoint,
    bounds: (i32, i32, i32, i32),
    rect: Rectangle,
) -> Point {
    let (min_lat, max_lat, min_lon, max_lon) = bounds;
    let outer_w = rect.size.width as f32;
    let outer_h = rect.size.height as f32;
    let usable_w = (outer_w * 0.95).max(1.0);
    let usable_h = (outer_h * 0.95).max(1.0);
    let mean_lat_deg = ((min_lat as f32) + (max_lat as f32)) * 0.5 / 10_000_000.0;
    let lon_scale = mean_lat_deg.to_radians().cos().abs().max(0.01);
    let x_span = (((max_lon - min_lon) as f32) * lon_scale).max(1.0);
    let y_span = ((max_lat - min_lat) as f32).max(1.0);
    let scale = (usable_w / x_span).min(usable_h / y_span);
    let plot_w = x_span * scale;
    let plot_h = y_span * scale;
    let offset_x = rect.top_left.x as f32 + (outer_w - plot_w) * 0.5;
    let offset_y = rect.top_left.y as f32 + (outer_h - plot_h) * 0.5;
    let x = offset_x + (((point.lon_e7 - min_lon) as f32) * lon_scale * scale);
    let y = offset_y + (plot_h - ((point.lat_e7 - min_lat) as f32) * scale);
    Point::new(
        (x.round() as i32).clamp(
            rect.top_left.x,
            rect.top_left.x + rect.size.width as i32 - 1,
        ),
        (y.round() as i32).clamp(
            rect.top_left.y,
            rect.top_left.y + rect.size.height as i32 - 1,
        ),
    )
}

pub fn approximate_distance_dm(a: TrackPoint, b: TrackPoint) -> u32 {
    let mean_lat_deg = ((a.lat_e7 as f32) + (b.lat_e7 as f32)) * 0.5 / 10_000_000.0;
    let lon_scale = mean_lat_deg.to_radians().cos().abs().max(0.01);
    let dy_m = ((b.lat_e7 - a.lat_e7) as f32 / 10_000_000.0).to_radians() * EARTH_RADIUS_M;
    let dx_m =
        ((b.lon_e7 - a.lon_e7) as f32 / 10_000_000.0).to_radians() * EARTH_RADIUS_M * lon_scale;
    let distance_m = (dx_m * dx_m + dy_m * dy_m).sqrt();
    if !distance_m.is_finite() || distance_m <= 0.0 {
        return 0;
    }
    let distance_dm = (distance_m * 10.0).round().max(0.0) as u32;
    if distance_dm <= HAVERSINE_THRESHOLD_DM {
        return distance_dm;
    }

    haversine_distance_dm(a, b).unwrap_or(distance_dm)
}

fn haversine_distance_dm(a: TrackPoint, b: TrackPoint) -> Option<u32> {
    let lat1 = ((a.lat_e7 as f32) / 10_000_000.0).to_radians();
    let lat2 = ((b.lat_e7 as f32) / 10_000_000.0).to_radians();
    let dlat = lat2 - lat1;
    let dlon = ((b.lon_e7 - a.lon_e7) as f32 / 10_000_000.0).to_radians();
    let sin_dlat = (dlat * 0.5).sin();
    let sin_dlon = (dlon * 0.5).sin();
    let h = sin_dlat * sin_dlat + lat1.cos() * lat2.cos() * sin_dlon * sin_dlon;
    let h = h.clamp(0.0, 1.0);
    let c = 2.0 * h.sqrt().atan2((1.0 - h).sqrt());
    let distance_m = EARTH_RADIUS_M * c;
    distance_m
        .is_finite()
        .then_some((distance_m * 10.0).round().max(0.0) as u32)
}

pub fn estimate_path_distance_dm(points: &[TrackPoint]) -> u32 {
    let mut total = 0u32;
    for pair in points.windows(2) {
        total = total.saturating_add(approximate_distance_dm(pair[0], pair[1]));
    }
    total
}

pub fn parse_track_point(latitude: &str, longitude: &str, speed: &str) -> Option<TrackPoint> {
    Some(TrackPoint {
        lat_e7: parse_display_coordinate(latitude)?,
        lon_e7: parse_display_coordinate(longitude)?,
        speed_kmh_tenths: parse_speed_kmh_tenths(speed).unwrap_or(0),
    })
}

pub fn pixel_distance_sq(a: Point, b: Point) -> i32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

pub fn pixel_triangle_area_twice(a: Point, b: Point, c: Point) -> i64 {
    i64::from(b.x - a.x) * i64::from(c.y - a.y) - i64::from(b.y - a.y) * i64::from(c.x - a.x)
}

fn previous_kept_index<const MAX: usize>(keep: &[bool; MAX], index: usize) -> Option<usize> {
    let mut cursor = index.checked_sub(1)?;
    loop {
        if keep[cursor] {
            return Some(cursor);
        }
        cursor = cursor.checked_sub(1)?;
    }
}

fn next_kept_index<const MAX: usize>(
    keep: &[bool; MAX],
    index: usize,
    len: usize,
) -> Option<usize> {
    let mut cursor = index + 1;
    while cursor < len {
        if keep[cursor] {
            return Some(cursor);
        }
        cursor += 1;
    }
    None
}

fn parse_display_coordinate(text: &str) -> Option<i32> {
    if text == "--" {
        return None;
    }

    let mut parts = text.split_whitespace();
    let degrees = parse_signed_i32(parts.next()?)?;
    let minutes = parse_decimal_scaled(parts.next()?, 7)?;
    let direction = parts.next()?.as_bytes().first().copied()?;

    let mut value = degrees
        .checked_mul(10_000_000)?
        .checked_add(minutes.checked_div(60)?)?;
    if direction == b'S' || direction == b'W' {
        value = -value;
    }
    Some(value)
}

fn parse_signed_i32(text: &str) -> Option<i32> {
    let mut value = 0i32;
    let mut seen = false;
    for byte in text.bytes() {
        if byte.is_ascii_digit() {
            value = value.checked_mul(10)?.checked_add(i32::from(byte - b'0'))?;
            seen = true;
        } else {
            return None;
        }
    }
    seen.then_some(value)
}

fn parse_decimal_scaled(text: &str, scale_digits: usize) -> Option<i32> {
    let mut whole = 0i32;
    let mut frac = 0i32;
    let mut frac_digits = 0usize;
    let mut after_dot = false;
    let mut seen = false;

    for byte in text.bytes() {
        if byte == b'.' {
            if after_dot {
                return None;
            }
            after_dot = true;
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        seen = true;
        let digit = i32::from(byte - b'0');
        if after_dot {
            if frac_digits < scale_digits {
                frac = frac.checked_mul(10)?.checked_add(digit)?;
                frac_digits += 1;
            }
        } else {
            whole = whole.checked_mul(10)?.checked_add(digit)?;
        }
    }

    while frac_digits < scale_digits {
        frac = frac.checked_mul(10)?;
        frac_digits += 1;
    }

    seen.then_some(
        whole
            .checked_mul(10_i32.pow(scale_digits as u32))?
            .checked_add(frac)?,
    )
}

fn parse_decimal_scaled_u32(text: &str, scale_digits: usize) -> Option<u32> {
    let mut whole = 0u32;
    let mut frac = 0u32;
    let mut frac_digits = 0usize;
    let mut after_dot = false;
    let mut seen = false;

    for byte in text.bytes() {
        if byte == b'.' {
            if after_dot {
                return None;
            }
            after_dot = true;
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        seen = true;
        let digit = u32::from(byte - b'0');
        if after_dot {
            if frac_digits < scale_digits {
                frac = frac.checked_mul(10)?.checked_add(digit)?;
                frac_digits += 1;
            }
        } else {
            whole = whole.checked_mul(10)?.checked_add(digit)?;
        }
    }

    while frac_digits < scale_digits {
        frac = frac.checked_mul(10)?;
        frac_digits += 1;
    }

    seen.then_some(
        whole
            .checked_mul(10_u32.pow(scale_digits as u32))?
            .checked_add(frac)?,
    )
}

fn parse_speed_kmh_tenths(text: &str) -> Option<u16> {
    if text == "--" || text.is_empty() {
        return Some(0);
    }

    let suffix = text.split_whitespace().last().unwrap_or_default();
    let numeric = text.split_whitespace().next().unwrap_or(text);
    let scaled = parse_decimal_scaled_u32(numeric, 1)?;
    let kmh_tenths = if suffix == "kn" {
        ((u64::from(scaled) * 1852) / 1000) as u32
    } else {
        scaled
    };
    Some(kmh_tenths.min(u32::from(u16::MAX)) as u16)
}
