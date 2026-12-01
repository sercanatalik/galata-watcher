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
//!
//! Where the measurement states the book's strategies (`add-strategy-risk`),
//! a table beneath the book risk lists each one's share of the VaR, a hedge's
//! negative, with `unattributed` and the diversification
//! (`add-strategy-risk-summary`): reported, never alerted on.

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
        /// The book's strategies, as galata-risk states them.
        strategies: Strategies,
    },
    /// galata-risk could not measure the book: the first reason.
    Unmeasured { what: String, why: String },
    /// No risk answer could be had.
    Unavailable,
}

/// At most this many strategies are named; the rest are one row.
pub const STRATEGIES_NAMED: usize = 5;

/// One row of the strategies table: a name and its share of the VaR, in USD
/// and in percent.
#[derive(Debug, Clone, PartialEq)]
pub struct StrategyShare {
    pub name: String,
    pub share_usd: f64,
    pub share_pct: f64,
}

/// The book's strategies, as the summary states them.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Strategies {
    /// The measurement states none: nothing is added to the summary.
    #[default]
    Absent,
    /// Each strategy, largest absolute share first: at most
    /// [`STRATEGIES_NAMED`] by name, then the rest summed as `N more`, then
    /// `unattributed` where any; and the diversification.
    Listed {
        rows: Vec<StrategyShare>,
        diversification_usd: Option<f64>,
    },
    /// galata-risk could not measure them: the first reason.
    Unmeasured { what: String, why: String },
}

/// The strategies of a measured book (`add-strategy-risk-summary`, D3, D4).
fn strategies(m: &Value) -> Strategies {
    if let Some(first) = m["strategies_unmeasured"].as_array().and_then(|u| u.first()) {
        return Strategies::Unmeasured {
            what: first["what"].as_str().unwrap_or("a strategy").to_string(),
            why: first["why"].as_str().unwrap_or("no reason given").to_string(),
        };
    }
    let share = |r: &Value| -> Option<StrategyShare> {
        Some(StrategyShare {
            name: r["strategy"].as_str()?.to_string(),
            share_usd: r["var_share_usd"].as_f64()?,
            share_pct: r["share_pct"].as_f64()?,
        })
    };
    let mut named: Vec<StrategyShare> = m["strategies"]
        .as_array()
        .map(|rows| rows.iter().filter_map(share).collect())
        .unwrap_or_default();
    let unattributed = share(&m["unattributed"]);
    if named.is_empty() && unattributed.is_none() {
        return Strategies::Absent;
    }
    named.sort_by(|a, b| {
        b.share_usd
            .abs()
            .total_cmp(&a.share_usd.abs())
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut rows: Vec<StrategyShare> = named.iter().take(STRATEGIES_NAMED).cloned().collect();
    let rest = &named[rows.len()..];
    if !rest.is_empty() {
        rows.push(StrategyShare {
            name: format!("{} more", rest.len()),
            share_usd: rest.iter().map(|r| r.share_usd).sum(),
            share_pct: rest.iter().map(|r| r.share_pct).sum(),
        });
    }
    rows.extend(unattributed.map(|u| StrategyShare {
        name: "unattributed".into(),
        ..u
    }));
    Strategies::Listed {
        rows,
        diversification_usd: m["diversification_usd"].as_f64(),
    }
}

/// The options' book totals, each `None` when galata-risk could not
/// measure it.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionTotals {
    pub gamma_loss_99_usd: Option<f64>,
    pub vega_loss_usd: Option<f64>,
    /// The volatility shock the vega loss is stated at, in points.
    pub vega_shock_points: f64,
    /// The options' greeks in USD, book totals (schema 3, `option-risk`);
    /// `None` under schemas 1 and 2.
    pub greeks: Option<UsdGreeks>,
}

/// The options' delta, gamma per 1% move, vega per volatility point and
/// theta per day, in USD; each `None` when galata-risk could not state it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsdGreeks {
    pub delta: Option<f64>,
    pub gamma_1pct: Option<f64>,
    pub vega_point: Option<f64>,
    pub theta_day: Option<f64>,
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
        greeks: m["option_risk"].as_object().map(|_| {
            let t = &m["option_risk"]["totals_usd"];
            UsdGreeks {
                delta: t["delta"].as_f64(),
                gamma_1pct: t["gamma_1pct"].as_f64(),
                vega_point: t["vega_point"].as_f64(),
                theta_day: t["theta_day"].as_f64(),
            }
        }),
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
        strategies: strategies(m),
    }
}

/// Ask galata-markets once; an error is `Unavailable`, never a failed summary.
pub async fn fetch(client: &Client, now_ms: u64) -> BookRisk {
    match client.get_json::<Value>("/v1/risk", &[]).await {
        Ok(answer) => read(Some(&answer), now_ms),
        Err(_) => BookRisk::Unavailable,
    }
}

pub(crate) fn dollars(v: f64) -> String {
    Decimal::from_f64(v.abs()).map_or_else(
        || format!("${v:.0}"),
        |d| format!("${}", alert::amount(d.round())),
    )
}

/// A share of the VaR in USD, signed.
fn signed_dollars(v: f64) -> String {
    if v.round() < 0.0 {
        format!("-{}", dollars(v))
    } else {
        dollars(v)
    }
}

/// A percentage of the VaR, whole, signed, never `-0%`.
fn percent(v: f64) -> String {
    let p = v.round();
    if p == 0.0 { "0%".into() } else { format!("{p:.0}%") }
}

/// **The book's strategies beneath its risk** (`add-strategy-risk-summary`,
/// D1, D2): a three-column table fitted to the summary's width, its names
/// shortened and its figures never; or why they are not measured; or
/// nothing.
fn with_strategies(m: Message, strategies: &Strategies) -> Message {
    match strategies {
        Strategies::Absent => m,
        Strategies::Unmeasured { what, why } => m.line(vec![words(format!(
            "Strategies not measured: {what}, {why}."
        ))]),
        Strategies::Listed { rows, diversification_usd } => {
            let mut table: Vec<Vec<String>> = rows
                .iter()
                .map(|r| vec![r.name.clone(), signed_dollars(r.share_usd), percent(r.share_pct)])
                .collect();
            if let Some(d) = diversification_usd {
                table.push(vec!["Diversification".into(), String::new(), dollars(*d)]);
            }
            // A negative share hedges the book: said once, on the heading.
            let heading = if rows.iter().any(|r| r.share_usd.round() < 0.0) {
                "Strategies (- hedges)"
            } else {
                "Strategies"
            };
            let fit = Fit { width: crate::pnl::WIDTH, shrink: 0 };
            m.heading(heading).table_fit(table, &[Align::Left, Align::Right, Align::Right], 2, fit)
        }
    }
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
            strategies,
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
                // Book totals only: the ladders and each underlying are the
                // desk's (schema 3, `option-risk`).
                if let Some(g) = o.greeks {
                    let signed = |v: Option<f64>| {
                        v.map_or_else(
                            || "not measured".to_string(),
                            |v| if v.round() < 0.0 { format!("-{}", dollars(v)) } else { dollars(v) },
                        )
                    };
                    rows.push(vec!["Opt delta".into(), signed(g.delta)]);
                    rows.push(vec!["Opt gamma/1%".into(), signed(g.gamma_1pct)]);
                    rows.push(vec!["Opt vega/vol".into(), signed(g.vega_point)]);
                    rows.push(vec!["Opt theta/day".into(), signed(g.theta_day)]);
                }
            }
            let heading = match stale_min {
                Some(min) => format!("Book risk, measured {min} min ago"),
                None => "Book risk".to_string(),
            };
            let fit = Fit { width: crate::pnl::WIDTH, shrink: 0 };
            let m = m.heading(heading).table_fit(rows, &[Align::Left, Align::Right], 2, fit);
            with_strategies(m, strategies)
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
                strategies: Strategies::Absent,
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

    fn schema_3(totals: Value) -> Value {
        answer(json!({
            "schema": 3, "measured_at": NOW * 1000, "var_99_usd": 1250.4, "gross_usd": 48210.75,
            "unmeasured": [], "factors": [{"factor": "ETH", "share_pct": 100.0}],
            "options": {"gamma_loss_99_usd": 194.77, "vega_loss_usd": 300.0, "vega_shock_points": 5.0,
                        "underlyings": [{"factor": "ETH"}], "unmeasured": []},
            "option_risk": {"shocks": [-0.1, 0.0, 0.1], "totals_usd": totals,
                "underlyings": [{"factor": "ETH", "ladder": {"spot": [1800.0, 2000.0, 2200.0],
                    "net_delta_usd": [23040.0, 9337.0, -5839.0]}}]}
        }))
    }

    #[test]
    fn a_schema_3_book_holding_options_states_its_usd_greeks_beneath_the_losses() {
        let a = schema_3(json!({"delta": -1600.0, "gamma_1pct": -800.0, "vega_point": -60.0, "theta_day": 85.0}));
        let m = with_risk(Message::new(), &read(Some(&a), NOW));
        let text = m.plain();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
        assert!(at("Vega at +5 vol") < at("Opt delta"), "beneath the option losses: {text}");
        assert!(text.contains("Opt delta -$1,600"), "{text}");
        assert!(text.contains("Opt gamma/1% -$800"), "{text}");
        assert!(text.contains("Opt vega/vol -$60"), "{text}");
        assert!(text.contains("Opt theta/day $85"), "{text}");
        assert!(!text.contains("23,040") && !text.contains("5,839"), "no ladder: {text}");
        let rows: Vec<String> = m.html().lines().filter_map(|l| Some(l.split("<code>").nth(1)?.split("</code>").next()?.to_string())).collect();
        assert!(rows.iter().all(|r| r.chars().count() <= crate::pnl::WIDTH), "{rows:#?}");
    }

    #[test]
    fn a_schema_3_greek_not_measured_says_so() {
        let a = schema_3(json!({"delta": 24000.0, "gamma_1pct": null, "vega_point": -90.0, "theta_day": 40.0}));
        let text = with_risk(Message::new(), &read(Some(&a), NOW)).plain();
        assert!(text.contains("Opt gamma/1% not measured"), "{text}");
        assert!(text.contains("Opt delta $24,000"), "{text}");
    }

    #[test]
    fn a_schema_2_book_holding_options_states_no_greek_line() {
        let a = answer(json!({
            "schema": 2, "measured_at": NOW * 1000, "var_99_usd": 10.0, "unmeasured": [], "factors": [],
            "options": {"gamma_loss_99_usd": 195.0, "vega_loss_usd": 300.0, "vega_shock_points": 5.0,
                        "underlyings": [{"factor": "ETH"}], "unmeasured": []}}));
        let text = with_risk(Message::new(), &read(Some(&a), NOW)).plain();
        assert!(text.contains("Gamma 99%") && text.contains("Vega at +5 vol"), "{text}");
        assert!(!text.contains("Opt "), "no greek line: {text}");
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

    // ---- add-strategy-risk-summary ---------------------------------------------

    /// A measured book of VaR 1,000 with `section` merged in.
    fn with_section(section: Value) -> Value {
        let mut m = json!({
            "schema": 3, "measured_at": NOW * 1000, "var_99_usd": 1000.0, "gross_usd": 80000.0,
            "unmeasured": [], "factors": [{"factor": "BTC", "share_pct": 100.0}]
        });
        for (k, v) in section.as_object().unwrap() {
            m[k] = v.clone();
        }
        answer(m)
    }

    fn strategy(name: &str, share: f64) -> Value {
        json!({"strategy": name, "exposure_usd": {"BTC": share * 40.0}, "var_alone_usd": share.abs(),
               "var_share_usd": share, "share_pct": share / 10.0})
    }

    /// Each row of each table, as sent.
    fn rows_of(m: &Message) -> Vec<String> {
        m.html()
            .lines()
            .filter_map(|l| Some(l.split("<code>").nth(1)?.split("</code>").next()?.to_string()))
            .collect()
    }

    #[test]
    fn two_strategies_one_hedging() {
        let a = with_section(json!({
            "strategies": [strategy("carry", -500.0), strategy("trend", 1500.0)],
            "unattributed": null, "diversification_usd": 1000.0, "strategies_unmeasured": []}));
        let r = read(Some(&a), NOW);
        let BookRisk::Measured { strategies: Strategies::Listed { rows, diversification_usd }, .. } = &r else {
            panic!("{r:?}")
        };
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["trend", "carry"], "largest absolute share first");
        assert_eq!(*diversification_usd, Some(1000.0));
        let m = with_risk(Message::new(), &r);
        let text = m.plain();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
        assert!(at("1-day VaR 99%") < at("Strategies (- hedges)"), "beneath the book risk: {text}");
        assert!(text.contains("trend $1,500 150%"), "{text}");
        assert!(text.contains("carry -$500 -50%"), "{text}");
        assert!(text.contains("Diversification $1,000"), "{text}");
        assert!(rows_of(&m).iter().all(|r| r.chars().count() <= crate::pnl::WIDTH), "{:#?}", rows_of(&m));
    }

    #[test]
    fn no_hedge_no_legend_and_unattributed_comes_last() {
        let a = with_section(json!({
            "strategies": [strategy("trend", 960.0)],
            "unattributed": {"strategy": "unattributed", "exposure_usd": {"BTC": 1600.0},
                             "var_alone_usd": 40.0, "var_share_usd": 40.0, "share_pct": 4.0},
            "diversification_usd": 0.0, "strategies_unmeasured": []}));
        let text = with_risk(Message::new(), &read(Some(&a), NOW)).plain();
        assert!(text.contains("Strategies:") && !text.contains("hedges"), "{text}");
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
        assert!(at("trend $960 96%") < at("unattributed $40 4%"), "{text}");
        assert!(text.contains("Diversification $0"), "{text}");
    }

    #[test]
    fn past_five_the_rest_are_one_row_summed() {
        let names = ["a", "b", "c", "d", "e", "f", "g"];
        let shares = [300.0, -250.0, 200.0, 150.0, 120.0, 20.0, 10.0];
        let list: Vec<Value> = names.iter().zip(shares).map(|(n, s)| strategy(n, s)).collect();
        let a = with_section(json!({"strategies": list, "unattributed": null,
            "diversification_usd": 500.0, "strategies_unmeasured": []}));
        let r = read(Some(&a), NOW);
        let BookRisk::Measured { strategies: Strategies::Listed { rows, .. }, .. } = &r else { panic!() };
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d", "e", "2 more"]);
        assert_eq!(rows[5].share_usd, 30.0);
        assert!(with_risk(Message::new(), &r).plain().contains("2 more $30 3%"));
    }

    #[test]
    fn a_long_name_is_cut_and_its_figures_kept_whole() {
        let a = with_section(json!({
            "strategies": [strategy("basis-carry-hyperliquid-vs-derive", -123456.0), strategy("x", 124456.0)],
            "unattributed": null, "diversification_usd": 1.0, "strategies_unmeasured": []}));
        let m = with_risk(Message::new(), &read(Some(&a), NOW));
        let rows = rows_of(&m);
        let long = rows.iter().find(|r| r.contains("-$123,456")).expect("the long row");
        assert_eq!(long.chars().count(), crate::pnl::WIDTH, "{long:?}");
        assert!(long.starts_with("basis-carry") && long.contains('…'), "{long:?}");
        assert!(long.ends_with("-12346%"), "{long:?}");
        assert!(rows.iter().all(|r| r.chars().count() <= crate::pnl::WIDTH), "{rows:#?}");
    }

    #[test]
    fn an_unmeasured_strategy_is_one_line_and_no_figure() {
        let a = with_section(json!({"strategies": [], "unattributed": null, "diversification_usd": null,
            "strategies_unmeasured": [
                {"what": "derive-xyz/s1 ETH-20261225-2000-C", "why": "its venue states no delta for it"},
                {"what": "hyperliquid/main PURR", "why": "no price for its factor PURR"}]}));
        let r = read(Some(&a), NOW);
        let text = with_risk(Message::new(), &r).plain();
        assert!(
            text.trim_end().ends_with(
                "Strategies not measured: derive-xyz/s1 ETH-20261225-2000-C, its venue states no delta for it."
            ),
            "{text}"
        );
        assert!(!text.contains("Strategies:") && !text.contains("Diversification"), "{text}");
    }

    #[test]
    fn a_measurement_without_strategies_reads_as_before() {
        let without = with_section(json!({}));
        let empty = with_section(json!({"strategies": [], "unattributed": null,
            "diversification_usd": null, "strategies_unmeasured": []}));
        let before = with_risk(Message::new(), &read(Some(&without), NOW));
        assert_eq!(with_risk(Message::new(), &read(Some(&empty), NOW)), before);
        assert!(!before.plain().contains("Strategies"), "{}", before.plain());
        // galata-risk's own recording, with and without its section.
        let recorded: Value = serde_json::from_str(include_str!("../tests/fixtures/risk_strategies.json")).unwrap();
        let mut stripped = recorded.clone();
        for key in ["strategies", "unattributed", "diversification_usd", "strategies_unmeasured"] {
            stripped["measurement"].as_object_mut().unwrap().remove(key);
        }
        let r = read(Some(&recorded), NOW);
        let BookRisk::Measured { strategies, .. } = &r else { panic!("{r:?}") };
        assert!(matches!(strategies, Strategies::Listed { rows, .. } if rows.len() == 1 && rows[0].name == "unattributed"));
        let s = read(Some(&stripped), NOW);
        assert!(matches!(&s, BookRisk::Measured { strategies: Strategies::Absent, .. }));
        let shown = with_risk(Message::new(), &r).plain();
        let as_before = with_risk(Message::new(), &s).plain();
        assert!(shown.starts_with(as_before.trim_end()), "the book risk unchanged:\n{shown}\n---\n{as_before}");
        assert!(shown.contains("unattributed"), "{shown}");
    }
}
