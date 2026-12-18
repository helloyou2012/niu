//! Smooth-scroll helper: converts pixel / fractional-line wheel deltas into whole lines.

#[derive(Debug, Default, Clone, Copy)]
pub struct ScrollAccumulator {
    remainder: f32,
}

impl ScrollAccumulator {
    /// Adds a delta measured in lines (may be fractional); returns whole lines to scroll.
    /// Positive = content moves down (towards older history).
    pub fn push_lines(&mut self, lines: f32) -> i32 {
        self.remainder += lines;
        let whole = self.remainder.trunc();
        self.remainder -= whole;
        whole as i32
    }

    pub fn push_pixels(&mut self, pixels: f32, line_height: f32) -> i32 {
        if line_height <= 0.0 {
            return 0;
        }
        self.push_lines(pixels / line_height)
    }

    pub fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_fractions() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push_lines(0.4), 0);
        assert_eq!(a.push_lines(0.4), 0);
        assert_eq!(a.push_lines(0.4), 1);
        assert_eq!(a.push_lines(-2.7), -2);
        assert_eq!(a.push_lines(-0.1), 0);
    }
}
