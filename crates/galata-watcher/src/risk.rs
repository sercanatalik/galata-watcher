//! **The book's risk, in the PnL summary** (`add-risk-controls`, design D7).
//!
//! galata-risk measures the book across every venue and galata-markets serves
//! the newest measurement at `/v1/risk`. The quarter-hourly summary asks for it
//! once and states it: the 1-day VaR at 99%, the gross exposure, and the
//! factor carrying the largest share of VaR — or that the book could not be
//! measured and why, or that no answer could be had. Nothing about it stops
//! the summary.
//!
//! Where the book holds options, a schema 2 measurement (`extend-book-risk`)
//! adds the options' gamma loss at 99% and vega loss with its shock, as book
//! totals; the per-ticker breakdown is the desk's, never the summary's.

use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde_json::Value;

use crate::alert;
use crate::client::Client;
use crate::message::{Align, Fit, Message, text as words};

/// A measurement older than this is stated with its age.
pub const STALE_MS: u64 = 15 * 60 * 1000;

/// The book's risk, as the summary states it.
#[derive(Debug, Clone, PartialEq)]
pub enum BookRisk {
    Measured {
        var_99_usd: f64,
        gross_usd: Option<f64>,
        /// The factor with the largest share of VaR, and that share in percent.
        largest: Option<(String, f64)>,
        /// Minutes since it was measured, when over [`STALE_MS`].
        stale_min: Option<u64>,
        /// The options' totals, when the book holds options (schema 2).
        options: Option<OptionTotals>,
    },
    /// galata-risk could not measure the book: the first reason.
    Unmeasured { what: String, why: String },
    /// No risk answer could be had.
    Unavailable,
}

/// The options' book totals, each `None` when galata-risk could not
/// measure it.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionTotals {
    pub gamma_loss_99_usd: Option<f64>,
    pub vega_loss_usd: Option<f64>,
    /// The volatility shock the vega loss is stated at, in points.
    pub vega_shock_points: f64,
}

/// The options' totals of a schema 2 measurement holding options; `None`
/// for a schema 1 measurement or a book with no option.
fn option_totals(m: &Value) -> Option<OptionTotals> {
    let o = &m["options"];
    if o["underlyings"].as_array().is_none_or(|u| u.is_empty()) {
        return None;
    }
    Some(OptionTotals {
        gamma_loss_99_usd: o["gamma_loss_99_usd"].as_f64(),
        vega_loss_usd: o["vega_loss_usd"].as_f64(),
        vega_shock_points: o["vega_shock_points"].as_f64()?,
    })
}

/// The book's risk from `/v1/risk`'s answer, read at `now_ms`.
pub fn read(answer: Option<&Value>, now_ms: u64) -> BookRisk {
    let Some(m) = answer.map(|a| &a["measurement"]) else {
        return BookRisk::Unavailable;
    };
    if let Some(first) = m["unmeasured"].as_array().and_then(|u| u.first()) {
        return BookRisk::Unmeasured {
            what: first["what"].as_str().unwrap_or("the book").to_string(),
            why: first["why"]
                .as_str()
                .unwrap_or("no reason given")
                .to_string(),
        };
    }
    let Some(var_99_usd) = m["var_99_usd"].as_f64() else {
        return BookRisk::Unavailable;
    };
    let largest = m["factors"].as_array().and_then(|fs| {
        fs.iter()
            .filter_map(|f| Some((f["factor"].as_str()?.to_string(), f["share_pct"].as_f64()?)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    });
    let measured_ms = m["measured_at"]
        .as_i64()
        .map(|us| (us / 1000).max(0) as u64);
    let stale_min = measured_ms.and_then(|ms| {
        let age = now_ms.saturating_sub(ms);
        (age > STALE_MS).then_some(age / 60_000)
    });
    BookRisk::Measured {
        var_99_usd,
        gross_usd: m["gross_usd"].as_f64(),
        largest,
        stale_min,
        options: option_totals(m),
    }
}

/// Ask galata-markets once; an error is `Unavailable`, never a failed summary.
pub async fn fetch(client: &Client, now_ms: u64) -> BookRisk {
    match client.get_json::<Value>("/v1/risk", &[]).await {
        Ok(answer) => read(Some(&answer), now_ms),
        Err(_) => BookRisk::Unavailable,
    }
}

fn dollars(v: f64) -> String {
    Decimal::from_f64(v.abs()).map_or_else(
        || format!("${v:.0}"),
        |d| format!("${}", alert::amount(d.round())),
    )
}

/// The summary with the book's risk added at its end.
pub fn with_risk(m: Message, risk: &BookRisk) -> Message {
    match risk {
        BookRisk::Measured {
            var_99_usd,
            gross_usd,
            largest,
            stale_min,
            options,
        } => {
            let mut rows = vec![vec!["1-day VaR 99%".to_string(), dollars(*var_99_usd)]];
            if let Some(g) = gross_usd {
                rows.push(vec!["Gross".into(), dollars(*g)]);
            }
            // The factor's name goes with its label, where a long one can be
            // cut to fit the phone's width; the figures are never cut.
            if let Some((factor, share)) = largest {
                rows.push(vec![format!("Largest {factor}"), format!("{share:.0}% of VaR")]);
            }
            if let Some(o) = options {
                let or_not = |v: Option<f64>| v.map_or_else(|| "not measured".to_string(), dollars);
                rows.push(vec!["Gamma 99%".into(), or_not(o.gamma_loss_99_usd)]);
                rows.push(vec![format!("Vega at +{} vol", o.vega_shock_points), or_not(o.vega_loss_usd)]);
            }
            let heading = match stale_min {
                Some(min) => format!("Book risk, measured {min} min ago"),
                None => "Book risk".to_string(),
            };
            let fit = Fit { width: crate::pnl::WIDTH, shrink: 0 };
            m.heading(heading).table_fit(rows, &[Align::Left, Align::Right], 2, fit)
        }
        BookRisk::Unmeasured { what, why } => m.line(vec![words(format!(
            "Book risk not measured: {what}, {why}."
        ))]),
        BookRisk::Unavailable => m.line(vec![words("Book risk unavailable.")]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_795_900_000_000;

    fn answer(m: Value) -> Value {
        json!({"position": 7, "measurement": m})
    }

    #[test]
    fn a_measured_book() {
        let a = answer(json!({
            "measured_at": (NOW - 60_000) * 1000, "var_99_usd": 1250.4, "gross_usd": 48210.75,
            "unmeasured": [],
            "factors": [{"factor": "ETH", "share_pct": 27.6}, {"factor": "BTC", "share_pct": 72.4}]
        }));
        let r = read(Some(&a), NOW);
        assert_eq!(
            r,
            BookRisk::Measured {
                var_99_usd: 1250.4,
                gross_usd: Some(48210.75),
                largest: Some(("BTC".into(), 72.4)),
                stale_min: None,
                options: None,
            }
        );
        let text = with_risk(Message::new(), &r).plain();
        assert!(
            text.contains("1-day VaR 99%") && text.contains("$1,250"),
            "{text}"
        );
        assert!(text.contains("$48,211"), "{text}");
        assert!(text.contains("BTC 72% of VaR"), "{text}");
        assert!(!text.contains("Gamma") && !text.contains("Vega"), "no option line: {text}");
    }

    #[test]
    fn a_book_holding_options_states_the_two_totals_and_no_breakdown() {
        let a = answer(json!({
            "schema": 2, "measured_at": NOW * 1000, "var_99_usd": 1250.4, "gross_usd": 48210.75,
            "unmeasured": [], "factors": [{"factor": "ETH", "share_pct": 100.0}],
            "breakdown": [{"factor": "ETH", "spot_usd": 0.0, "perp_usd": 2000.0, "options_usd": -1600.0, "net_usd": 400.0, "legs": []}],
            "options": {"gamma_loss_99_usd": 194.77, "vega_loss_usd": 300.0, "vega_shock_points": 5.0,
                        "underlyings": [{"factor": "ETH"}], "unmeasured": []}
        }));
        let text = with_risk(Message::new(), &read(Some(&a), NOW)).plain();
        assert!(text.contains("Gamma 99%") && text.contains("$195"), "{text}");
        assert!(text.contains("Vega at +5 vol $300"), "{text}");
        assert!(!text.contains("$2,000") && !text.contains("net"), "no breakdown: {text}");
    }

    #[test]
    fn the_block_fits_the_phone_and_cuts_only_a_long_factor_name() {
        let a = answer(json!({
            "schema": 2, "measured_at": NOW * 1000, "var_99_usd": 12345.0, "gross_usd": 1234567.0,
            "unmeasured": [], "factors": [{"factor": "xyz:A_VERY_LONG_FACTOR", "share_pct": 99.0}],
            "options": {"gamma_loss_99_usd": null, "vega_loss_usd": 300.0, "vega_shock_points": 5.0,
                        "underlyings": [{"factor": "ETH"}], "unmeasured": []}
        }));
        let m = with_risk(Message::new(), &read(Some(&a), NOW));
        let rows: Vec<String> = m.html().lines().filter_map(|l| Some(l.split("<code>").nth(1)?.split("</code>").next()?.to_string())).collect();
        assert!(rows.iter().all(|r| r.chars().count() <= crate::pnl::WIDTH), "{rows:#?}");
        let text = m.plain();
        assert!(text.contains("Largest xyz:A_VER… 99% of VaR"), "{text}");
        assert!(text.contains("1-day VaR 99% $12,345") && text.contains("Gamma 99% not measured"), "{text}");
    }

    #[test]
    fn a_schema_1_measurement_states_no_option_line() {
        let a = answer(json!({"schema": 1, "measured_at": NOW * 1000, "var_99_usd": 10.0,
            "gross_usd": 100.0, "unmeasured": [], "factors": []}));
        let r = read(Some(&a), NOW);
        assert!(matches!(r, BookRisk::Measured { options: None, .. }));
        let text = with_risk(Message::new(), &r).plain();
        assert!(text.contains("$10") && !text.contains("Gamma"), "{text}");
    }

    #[test]
    fn a_book_with_no_option_states_no_option_line_under_schema_2() {
        let a = answer(json!({"schema": 2, "measured_at": NOW * 1000, "var_99_usd": 10.0,
            "unmeasured": [], "factors": [],
            "options": {"gamma_loss_99_usd": 0.0, "vega_loss_usd": 0.0, "vega_shock_points": 5.0, "underlyings": [], "unmeasured": []}}));
        assert!(matches!(read(Some(&a), NOW), BookRisk::Measured { options: None, .. }));
    }

    #[test]
    fn an_unmeasured_option_figure_says_so() {
        let a = answer(json!({"schema": 2, "measured_at": NOW * 1000, "var_99_usd": 10.0,
            "unmeasured": [], "factors": [],
            "options": {"gamma_loss_99_usd": null, "vega_loss_usd": 300.0, "vega_shock_points": 5.0,
                        "underlyings": [{"factor": "ETH"}], "unmeasured": [{"what": "x", "why": "no gamma"}]}}));
        let text = with_risk(Message::new(), &read(Some(&a), NOW)).plain();
        assert!(text.contains("Gamma 99%") && text.contains("not measured"), "{text}");
    }

    #[test]
    fn an_unmeasured_book_names_why() {
        let a = answer(json!({"measured_at": NOW * 1000, "var_99_usd": null,
            "unmeasured": [{"what": "NVDA", "why": "no daily history for this factor"}], "factors": []}));
        let r = read(Some(&a), NOW);
        let text = with_risk(Message::new(), &r).plain();
        assert_eq!(
            text.trim(),
            "Book risk not measured: NVDA, no daily history for this factor."
        );
    }

    #[test]
    fn no_answer_is_unavailable_and_an_old_one_says_its_age() {
        assert_eq!(read(None, NOW), BookRisk::Unavailable);
        assert!(
            with_risk(Message::new(), &BookRisk::Unavailable)
                .plain()
                .contains("Book risk unavailable.")
        );
        let old = answer(
            json!({"measured_at": (NOW - 40 * 60_000) * 1000, "var_99_usd": 10.0, "gross_usd": 100.0, "unmeasured": [], "factors": []}),
        );
        let text = with_risk(Message::new(), &read(Some(&old), NOW)).plain();
        assert!(text.contains("measured 40 min ago"), "{text}");
    }
}
