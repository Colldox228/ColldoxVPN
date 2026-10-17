//! `GET /admin` — the summary: KPI tiles, revenue for 30 days and sessions
//! for 24 hours (server-side SVG charts), the latest payments and the state
//! of the servers.

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use nyqorix_portal_core::domain::{PaymentFilter, ServerView};
use nyqorix_portal_core::util::DAY;
use nyqorix_portal_core::AppState;

use super::payments::PaymentRow;
use super::servers::ServerRow;
use super::{user_refs, Admin, AdminCtx};
use crate::charts::{buckets, Agg, Chart, Kind, Series, Unit};
use crate::ctx::Ctx;
use crate::render::{page, portal_error_page};

#[derive(Template)]
#[template(path = "admin/dashboard.html")]
struct DashboardTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    users_total: String,
    users_new_7d: String,
    balances_total: String,
    active_subs: String,
    trial_subs: String,
    revenue_30d: String,
    online_sessions: String,
    servers_line: String,
    servers_ok: bool,
    revenue_chart: String,
    sessions_chart: String,
    payments: Vec<PaymentRow>,
    servers: Vec<ServerRow>,
    servers_error: String,
}

/// 24 hours of all servers' sessions in 10-minute steps.
pub(super) fn sessions_chart(
    id: &str,
    samples: &[(i64, i64)],
    now: i64,
    tz: i32,
    title: &str,
) -> Chart {
    let step = 600;
    let end = now - now.rem_euclid(step) + step;
    let start = end - DAY;
    Chart {
        id: id.into(),
        title: title.into(),
        kind: Kind::Line,
        unit: Unit::Count,
        start,
        end,
        tz,
        daily: false,
        series: vec![Series {
            name: "Сессии".into(),
            points: buckets(samples, start, end, step, Agg::Avg),
        }],
    }
}

pub(super) async fn show(State(app): State<AppState>, Admin(a): Admin) -> Response {
    let p = &app.portal;
    let ctx = &a.ctx;
    let tz = ctx.tz();
    let now = ctx.now;
    let stats = match p.dashboard_stats().await {
        Ok(s) => s,
        Err(e) => return portal_error_page(ctx, &e),
    };
    let series = p.total_series(now - DAY - 600).await.unwrap_or_default();
    let samples: Vec<(i64, i64)> = series.iter().map(|m| (m.ts, m.sessions)).collect();
    let first_day = stats.revenue_by_day.first().map(|d| d.0).unwrap_or(now);
    let revenue = Chart {
        id: "rev30".into(),
        title: "Выручка по дням за 30 дней".into(),
        kind: Kind::Area,
        unit: Unit::Money,
        start: first_day,
        end: first_day + 30 * DAY,
        tz,
        daily: true,
        series: vec![Series {
            name: "Выручка".into(),
            points: stats
                .revenue_by_day
                .iter()
                .map(|(day, m)| (day + DAY / 2, Some(m.minor())))
                .collect(),
        }],
    };
    let sessions = sessions_chart("ses24", &samples, now, tz, "Активные сессии за 24 часа");

    let recent = p
        .list_payments(&PaymentFilter {
            page: 1,
            per_page: 8,
            ..Default::default()
        })
        .await
        .map(|pg| pg.items)
        .unwrap_or_default();
    let refs = user_refs(&app, recent.iter().map(|x| x.user_id).collect()).await;
    let payments = recent
        .iter()
        .map(|x| PaymentRow::new(x, &refs, tz, now))
        .collect();

    let (servers, servers_error): (Vec<ServerView>, String) = match p.list_servers().await {
        Ok(s) => (s, String::new()),
        Err(e) => {
            tracing::warn!(code = e.code(), error = %e, "dashboard: servers unavailable");
            (Vec::new(), e.user_message())
        }
    };
    let servers_ok = servers_error.is_empty()
        && stats.servers_total > 0
        && stats.servers_online == stats.servers_total;
    let tpl = DashboardTpl {
        ctx,
        a: &a,
        users_total: grouped(stats.users_total),
        users_new_7d: format!("+{} за 7 дней", stats.users_new_7d),
        balances_total: stats.balances_total.to_string(),
        active_subs: grouped(stats.active_subs),
        trial_subs: format!("из них пробных: {}", stats.trial_subs),
        revenue_30d: stats.revenue_30d.to_string(),
        online_sessions: grouped(stats.online_sessions),
        servers_line: if stats.servers_total > 0 {
            format!(
                "серверов в сети: {} из {}",
                stats.servers_online, stats.servers_total
            )
        } else {
            "нет данных мониторинга".into()
        },
        servers_ok,
        revenue_chart: revenue.html(),
        sessions_chart: sessions.html(),
        payments,
        servers: servers.iter().map(|s| ServerRow::new(s, now, tz)).collect(),
        servers_error,
    };
    page(ctx, &tpl)
}

/// `12 480` (thin no-break spaces between groups).
pub(super) fn grouped(v: i64) -> String {
    nyqorix_portal_core::Money::from_minor(v.saturating_mul(100)).format_amount()
}

#[cfg(test)]
mod tests {
    #[test]
    fn grouping() {
        assert_eq!(super::grouped(1284), "1\u{a0}284");
        assert_eq!(super::grouped(7), "7");
    }
}
