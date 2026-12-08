//! Values sampled on a regular grid, drawn as one color a cell.
//!
//! The samples include both ends of each axis, so the first and last columns and rows are
//! centered on the chart's edges.

use crate::chart::Chart;
use crate::colormap::ColorMap;
use crate::primitives::{Point, Primitives, Quad, Rgba};

#[derive(Clone, Copy, Debug)]
pub struct Grid<'a> {
    pub columns: usize,
    pub rows: usize,
    /// Column by column along x, each from the low end of y up. `None` is a cell with no
    /// value. Cells past the end of the slice have none.
    pub values: &'a [Option<f64>],
}

impl Grid<'_> {
    pub fn get(&self, column: usize, row: usize) -> Option<f64> {
        (column < self.columns && row < self.rows)
            .then(|| self.values.get(column * self.rows + row).copied().flatten())
            .flatten()
    }

    /// The least and greatest finite value.
    pub fn range(&self) -> Option<(f64, f64)> {
        self.values.iter().flatten().filter(|value| value.is_finite()).fold(None, |range, &value| {
            Some(range.map_or((value, value), |(lo, hi): (f64, f64)| (lo.min(value), hi.max(value))))
        })
    }

    /// Each value as the share of the grid's values below it, 0 to 1. Colored by these,
    /// every color covers the same count of cells, whatever the values' spread.
    pub fn ranks(&self) -> Vec<Option<f64>> {
        let mut sorted: Vec<f64> = self.values.iter().flatten().copied().filter(|value| value.is_finite()).collect();
        sorted.sort_by(f64::total_cmp);
        let last = sorted.len().saturating_sub(1).max(1) as f64;
        self.values
            .iter()
            .map(|value| {
                let value = value.filter(|value| value.is_finite())?;
                Some(sorted.partition_point(|other| *other < value) as f64 / last)
            })
            .collect()
    }

    /// One pixel a cell as 8-bit RGBA, row by row from the high end of y down, which is the
    /// order an image is stored in. Values outside `range` take the color of its nearer end.
    pub fn rgba8(&self, map: ColorMap, range: (f64, f64), missing: Rgba) -> Vec<[u8; 4]> {
        let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut pixels = Vec::with_capacity(self.columns * self.rows);
        for row in (0..self.rows).rev() {
            for column in 0..self.columns {
                let Rgba(r, g, b, a) = self.get(column, row).map_or(missing, |value| map.sample_in(value, range));
                pixels.push([byte(r), byte(g), byte(b), byte(a)]);
            }
        }
        pixels
    }
}

impl Chart<'_> {
    /// One quad for each cell of `grid` that has a value, with the grid's ends on the
    /// chart's ranges. The outer cells are cut at the chart's area.
    pub fn grid(&self, grid: &Grid, map: ColorMap, range: (f64, f64)) -> Primitives {
        if grid.columns < 2 || grid.rows < 2 {
            return Primitives::default();
        }
        let (width, height) = (
            self.area.width / (grid.columns - 1) as f32,
            self.area.height / (grid.rows - 1) as f32,
        );
        let (right, bottom) = (self.area.x + self.area.width, self.area.y + self.area.height);
        let mut quads = Vec::new();
        for column in 0..grid.columns {
            for row in 0..grid.rows {
                let Some(value) = grid.get(column, row) else { continue };
                let (x, y) = (self.area.x + column as f32 * width, bottom - row as f32 * height);
                quads.push(Quad {
                    min: Point::new((x - 0.5 * width).max(self.area.x), (y - 0.5 * height).max(self.area.y)),
                    max: Point::new((x + 0.5 * width).min(right), (y + 0.5 * height).min(bottom)),
                    color: map.sample_in(value, range),
                });
            }
        }
        Primitives { quads, ..Primitives::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::{Axis, Rect};
    use crate::primitives::Monospace;

    const VALUES: [Option<f64>; 6] = [Some(0.0), Some(1.0), None, Some(3.0), Some(4.0), Some(5.0)];
    const GRID: Grid = Grid { columns: 3, rows: 2, values: &VALUES };

    #[test]
    fn pixels_are_stored_from_the_top_row_down() {
        let missing = Rgba(0.0, 0.0, 0.0, 0.0);
        let pixels = GRID.rgba8(ColorMap::Viridis, GRID.range().unwrap(), missing);
        assert_eq!(pixels.len(), 6);
        // The top row is each column's second value, and the second column's first is missing.
        let color = |value: f64| {
            let Rgba(r, g, b, _) = ColorMap::Viridis.sample_in(value, (0.0, 5.0));
            [r, g, b].map(|channel| (channel * 255.0).round() as u8)
        };
        assert_eq!(pixels[0][..3], color(1.0));
        assert_eq!(pixels[2][..3], color(5.0));
        assert_eq!(pixels[3][..3], color(0.0));
        assert_eq!(pixels[4], [0, 0, 0, 0]);
    }

    #[test]
    fn ranks_spread_values_evenly_whatever_their_size() {
        let values = [Some(1.0), Some(1.1), None, Some(1e9), Some(1.2), Some(50.0)];
        let ranks = Grid { columns: 3, rows: 2, values: &values }.ranks();
        assert_eq!(ranks, [Some(0.0), Some(0.25), None, Some(1.0), Some(0.5), Some(0.75)]);
    }

    #[test]
    fn the_quads_cover_the_area_and_no_more() {
        let area = Rect { x: 10.0, y: 20.0, width: 100.0, height: 50.0 };
        let metrics = Monospace::default();
        let chart = Chart::new(area, Axis::linear((0.0, 1.0)), Axis::linear((0.0, 1.0)), &metrics);
        let quads = chart.grid(&GRID, ColorMap::Viridis, (0.0, 5.0)).quads;
        assert_eq!(quads.len(), 5);
        let covered: f32 = quads.iter().map(|quad| (quad.max.x - quad.min.x) * (quad.max.y - quad.min.y)).sum();
        // The missing cell is a middle column's lower half: a quarter of the width, half the height.
        assert!((covered - (100.0 * 50.0 - 50.0 * 25.0)).abs() < 1e-3, "{covered}");
        assert!(quads.iter().all(|quad| quad.min.x >= 10.0 && quad.max.x <= 110.0 && quad.min.y >= 20.0 && quad.max.y <= 70.0));
    }
}
