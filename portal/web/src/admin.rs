//! ADMIN AREA (`/admin*`, design §9 «Админка») — part 2 of this crate.
//!
//! [`routes`] is merged into [`crate::router`] *before* the middleware
//! layers, so every admin route gets the security headers, the `Origin`
//! check for POSTs, the rate limits and the 64 KiB body limit (the APK
//! upload route should set its own `DefaultBodyLimit` of 200 MiB as a route
//! layer; the innermost limit wins).
//!
//! What the admin part can reuse:
//! * [`crate::ctx::Ctx`] (`ctx.session` with `admin: bool`,
//!   `ctx.is_admin`), [`crate::ctx::csrf_ok`] / [`crate::ctx::csrf_failed`]
//!   and [`crate::ctx::LkForm`] as the model for an admin form extractor;
//! * [`crate::render`]: `page`, `page_status`, `error_page`, `redirect`,
//!   `redirect_flash`, `redirect_error`, `no_store` (node token page);
//! * templates: `base.html` (blocks `title`, `content`, `subnav`),
//!   `partials/ui.html` (flash, KPI, empty state, badges) and the CSS
//!   components documented at the top of `static/css/nyqorix.css`;
//! * sign-in: `/login?scope=admin` (widget, 1-hour `auth_date`) and
//!   `/auth/link` with an admin token create a 12-hour admin session and
//!   lead to `/admin`.

use axum::Router;
use nyqorix_portal_core::AppState;

/// Admin routes. Empty until the admin part is implemented.
pub fn routes() -> Router<AppState> {
    Router::new()
}
