use crate::error::Result;

const MAX_DUTY_PERCENT: u8 = 100;

/// A fan duty curve for a single Celsius temperature reading.
#[derive(Debug, Clone, PartialEq)]
pub struct FanCurve {
    points: Vec<FanCurvePoint>,
}

impl FanCurve {
    pub fn new(points: Vec<FanCurvePoint>) -> Result<Self> {
        if points.len() < 2 {
            return Err("A fan curve needs at least two points".into());
        }
        if points.iter().any(|point| !point.temperature_c.is_finite()) {
            return Err("Fan curve temperatures must be finite".into());
        }
        if points
            .iter()
            .any(|point| point.duty_percent > MAX_DUTY_PERCENT)
        {
            return Err("Fan duty must be between 0% and 100%".into());
        }
        if points
            .windows(2)
            .any(|pair| pair[0].temperature_c >= pair[1].temperature_c)
        {
            return Err("Fan curve temperatures must increase strictly".into());
        }
        if points
            .windows(2)
            .any(|pair| pair[0].duty_percent > pair[1].duty_percent)
        {
            return Err("Fan duty must not decrease as temperature rises".into());
        }
        if points.last().map(|point| point.duty_percent) != Some(MAX_DUTY_PERCENT) {
            return Err("The final fan curve point must use 100% duty".into());
        }
        Ok(Self { points })
    }

    /// Uses full duty if the sensor does not supply a valid temperature.
    pub fn duty_percent(&self, temperature_c: Option<f32>) -> u8 {
        let Some(temperature_c) = temperature_c.filter(|temperature| temperature.is_finite())
        else {
            return MAX_DUTY_PERCENT;
        };
        if temperature_c <= self.points[0].temperature_c {
            return self.points[0].duty_percent;
        }

        let Some([lower, upper]) = self
            .points
            .windows(2)
            .find(|pair| temperature_c <= pair[1].temperature_c)
        else {
            return MAX_DUTY_PERCENT;
        };
        let lower_temperature = f64::from(lower.temperature_c);
        let upper_temperature = f64::from(upper.temperature_c);
        let fraction = (f64::from(temperature_c) - lower_temperature)
            / (upper_temperature - lower_temperature);
        let duty = f64::from(lower.duty_percent)
            + fraction * f64::from(upper.duty_percent - lower.duty_percent);
        duty.ceil() as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FanCurvePoint {
    pub temperature_c: f32,
    pub duty_percent: u8,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(temperature_c: f32, duty_percent: u8) -> FanCurvePoint {
        FanCurvePoint {
            temperature_c,
            duty_percent,
        }
    }

    fn curve() -> FanCurve {
        FanCurve::new(vec![point(30.0, 25), point(50.0, 60), point(70.0, 100)]).unwrap()
    }

    #[test]
    fn duty_clamps_at_endpoints_and_interpolates_within_each_segment() {
        let curve = curve();
        assert_eq!(curve.duty_percent(Some(20.0)), 25);
        assert_eq!(curve.duty_percent(Some(30.0)), 25);
        assert_eq!(curve.duty_percent(Some(40.0)), 43);
        assert_eq!(curve.duty_percent(Some(50.0)), 60);
        assert_eq!(curve.duty_percent(Some(60.0)), 80);
        assert_eq!(curve.duty_percent(Some(70.0)), 100);
        assert_eq!(curve.duty_percent(Some(90.0)), 100);
    }

    #[test]
    fn absent_or_nonfinite_temperature_returns_full_duty() {
        let curve = curve();
        for reading in [
            None,
            Some(f32::NAN),
            Some(f32::INFINITY),
            Some(f32::NEG_INFINITY),
        ] {
            assert_eq!(curve.duty_percent(reading), 100);
        }
    }

    #[test]
    fn rejects_insufficient_points_and_invalid_temperatures() {
        assert!(FanCurve::new(vec![]).is_err());
        assert!(FanCurve::new(vec![point(70.0, 100)]).is_err());
        assert!(FanCurve::new(vec![point(f32::NAN, 50), point(70.0, 100)]).is_err());
        assert!(FanCurve::new(vec![point(70.0, 50), point(70.0, 100)]).is_err());
        assert!(FanCurve::new(vec![point(75.0, 50), point(70.0, 100)]).is_err());
    }

    #[test]
    fn rejects_invalid_or_decreasing_duties() {
        assert!(FanCurve::new(vec![point(30.0, 101), point(70.0, 100)]).is_err());
        assert!(FanCurve::new(vec![point(30.0, 50), point(50.0, 40), point(70.0, 100)]).is_err());
        assert!(FanCurve::new(vec![point(30.0, 50), point(70.0, 90)]).is_err());
    }
}
