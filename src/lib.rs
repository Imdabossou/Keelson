//! Keelson: a multi-tenant cloud ERP.
pub mod actions;
pub mod bill_lines;
pub mod statement_read;
pub mod assistant;
pub mod bank_holidays;
pub mod people;
pub mod print_agent;
pub mod privacy;
pub mod reader;
pub mod tidy;
pub mod printing;
pub mod as2;
pub mod auth;
pub mod bankfiles;
pub mod automation;
pub mod billing;
pub mod books;
pub mod calc;
pub mod company_copy;
pub mod config;
pub mod crud;
pub mod ctx;
pub mod data_io;
pub mod db;
pub mod demo;
pub mod demo_more;
pub mod depth;
pub mod designer;
pub mod doc_layouts;
pub mod drafting;
pub mod form_fill;
pub mod documents;
pub mod edi;
pub mod edi_transport;
pub mod emailing;
pub mod error;
pub mod fieldwork;
pub mod files;
pub mod group;
pub mod guided;
pub mod hmrc;
pub mod income_tax;
pub mod gl;
pub mod mail;
pub mod identity;
pub mod jobs;
pub mod mailbox;
pub mod meta;
pub mod net;
pub mod openapi;
pub mod operations;
pub mod orders;
pub mod payroll;
pub mod planning;
pub mod promise;
pub mod payruns;
pub mod pdf;
pub mod layout;
pub mod pay;
pub mod portal;
pub mod processes;
pub mod reports;
pub mod rti;
pub mod scim;
pub mod secrets;
pub mod seed;
pub mod shop;
pub mod sso;
pub mod stock;
pub mod system;
pub mod subledger;
pub mod totp;
pub mod contracts;
pub mod rfq;
pub mod factory;
pub mod pos;
pub mod routes;
pub mod explore;
pub mod opening;
pub mod treasury;
pub mod tenants;
pub mod themes;
pub mod users;
pub mod web;
pub mod webhooks;
pub mod workflow;

use axum::Router;
use axum::routing::{delete, get, post};
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub cfg: Arc<config::Config>,
    pub limiter: Arc<auth::Limiter>,
    pub mailer: mail::Mailer,
    pub vault: secrets::Vault,
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/auth/signup", post(auth::signup))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/logout-all", post(auth::logout_all))
        .route("/auth/events", get(auth::events))
        .route("/auth/switch", post(auth::switch))
        .route("/auth/company", post(auth::new_company))
        .route("/auth/company-order", axum::routing::put(auth::company_order))
        .route("/auth/menu-style", axum::routing::put(auth::menu_style))
        .route("/auth/motion", axum::routing::put(auth::motion))
        .route("/read/{res}", post(reader::read_bill))
        .route("/assistant", post(assistant::answer))
        .route("/help", get(assistant::guides))
        .route("/admin/assistant", get(assistant::status).put(assistant::switch))
        .route("/admin/assistant/download", post(assistant::download))
        .route("/admin/assistant/choose", post(assistant::choose))
        .route("/admin/assistant/models/{key}", axum::routing::delete(assistant::remove))
        .route("/auth/password", post(auth::change_password))
        .route("/auth/accept-invite", post(auth::accept_invite))
        .route("/auth/verify-email", post(auth::verify_email))
        .route("/edi/{tenant}/{partner}/in", post(edi_transport::inbound))
        .route("/unsubscribe", post(depth::unsubscribe))
        .route("/auth/resend-verification", post(auth::resend_verification))
        .route("/auth/2fa/setup", post(auth::totp_setup))
        .route("/auth/2fa/enable", post(auth::totp_enable))
        .route("/auth/2fa/disable", post(auth::totp_disable))
        .route("/auth/2fa/verify", post(auth::totp_verify))
        .route("/admin/company", post(auth::company_settings))
        .route("/admin/sso", get(sso::get_settings).put(sso::put_settings))
        .route("/admin/portal-invite", post(portal::invite))
        .route("/auth/sso/{company}/start", get(sso::start))
        .route("/auth/sso/callback", get(sso::callback))
        .route("/billing", get(billing::status))
        .route("/billing/checkout", post(billing::checkout))
        .route("/billing/portal", post(billing::portal))
        .route("/billing/webhook", post(billing::webhook))
        .route("/configurators/{id}/options", get(factory::options))
        .route("/configurators/{id}/build", post(factory::build))
        .route("/machines/events", post(factory::machine_event))
        .route("/pos/sale", post(pos::sale))
        .route("/pos/refund", post(pos::refund))
        .route("/pos/sales/{number}", get(pos::find_sale))
        .route("/pos/receipt/{invoice}", get(pos::receipt))
        .route("/pos/registers/{id}", get(pos::register_state))
        .route("/portal/summary", get(portal::summary))
        .route("/portal/articles", get(portal::articles))
        .route("/portal/catalogue", get(portal::catalogue))
        .route("/portal/orders", post(portal::place_order))
        .route("/portal/orders/preview", post(portal::preview))
        .route("/portal/invoices/{id}", get(portal::invoice))
        .route("/portal/service-requests", post(portal::service_request))
        .route("/hmrc", get(hmrc::status))
        .route("/hmrc/settings", post(hmrc::settings))
        .route("/hmrc/connect", post(hmrc::connect))
        .route("/hmrc/callback", get(hmrc::callback))
        .route("/hmrc/obligations", get(hmrc::obligations))
        .route("/hmrc/itsa/settings", post(income_tax::settings))
        .route("/hmrc/itsa/businesses", get(income_tax::businesses))
        .route("/hmrc/itsa/obligations", get(income_tax::obligations))
        .route("/payroll/settings", get(payroll::get_settings).put(payroll::put_settings))
        .route("/payroll/runs/{id}/fps.xml", get(rti::fps))
        .route("/payroll/eps.xml", get(rti::eps))
        .route("/designer/datasets", get(designer::datasets))
        .route("/designer/run", post(designer::run_adhoc))
        .route("/dashboards/{id}/data", get(designer::dashboard_data))
        .route("/designer/preview.pdf", post(designer::preview_pdf))
        .route("/designer/{id}/run", get(designer::run_saved))
        .route("/designer/{id}/export.csv", get(designer::export_saved))
        .route("/designer/{id}/export.xlsx", get(designer::export_saved_xlsx))
        .route("/designer/{id}/export.pdf", get(designer::export_saved_pdf))
        .route("/reports/{name}/export.pdf", get(reports::export_pdf))
        .route("/dashboard/role-layout", axum::routing::put(reports::save_role_layout))
        .route("/bank-feed/{bank}", post(bankfiles::push_feed))
        .route("/edi/outbound/{kind}/{id}", get(edi::outbound))
        .route("/admin/online-payments", get(pay::get_settings).put(pay::put_settings))
        .route("/pay/webhook/{company}", post(pay::webhook))
        .route("/portal/invoices/{id}/pay", post(portal::pay))
        .route("/shop/stock", get(shop::stock))
        .route("/shop/{company}/{connection}/orders", post(shop::webhook))
        .route("/pdf/statement/{party}", get(documents::statement))
        .route("/pdf/pro-forma/{id}", get(documents::pro_forma))
        .route("/pdf/cis/{id}", get(documents::cis_statement))
        .route("/pdf/{res}/{id}", get(documents::document))
        .route("/portal/invoices/{id}/pdf", get(documents::portal_invoice))
        .route("/admin/branding", get(documents::get_branding).put(documents::put_branding))
        .route("/admin/document-layouts", get(doc_layouts::list))
        .route("/admin/document-layouts/{doc}", axum::routing::put(doc_layouts::put).delete(doc_layouts::remove))
        .route("/admin/document-layouts/{doc}/preview.pdf", post(doc_layouts::preview))
        .route("/admin/branding/logo", axum::routing::put(documents::put_logo))
        .route("/workflow/{res}/{id}", get(workflow::position).post(workflow::advance))
        .route("/workflow-layout/{id}", axum::routing::put(workflow::save_layout))
        .route("/data-exports/{id}/download", get(data_io::download))
        .route("/reports/{name}/export.xlsx", get(reports::export_xlsx))
        .route("/system/status", get(system::status))
        .route("/system/machine", get(system::machine))
        .route("/system/sessions", get(system::sessions))
        .route("/system/sessions/{id}", delete(system::end_session))
        .route("/system/idle", axum::routing::put(system::set_idle))
        .route("/system/allowed-addresses", get(system::allowed_addresses).put(system::set_allowed_addresses))
        .route("/dashboard/layout", axum::routing::put(reports::save_layout))
        .route("/scan/{code}", get(operations::lookup))
        .route("/stock-counts/{id}/scan", post(operations::scan_count))
        .route("/shipments/{id}/pack", post(operations::scan_pack))
        .route("/portal/cases", post(portal::raise_case))
        .route("/pay-runs/{id}/bacs.csv", get(payruns::bacs_csv))
        .route("/pay-runs/{id}/sepa.xml", get(payruns::sepa_xml))
        .route("/group/accounts", get(group::accounts))
        .route("/group/companies", get(group::companies))
        .route("/group/report", get(group::report))
        .route("/group/intercompany", post(group::post_intercompany))
        .route("/scim/v2/ServiceProviderConfig", get(scim::service_config))
        .route("/scim/v2/ResourceTypes", get(scim::resource_types))
        .route("/scim/v2/Schemas", get(scim::schemas))
        .route("/scim/v2/Users", get(scim::users_list).post(scim::users_create))
        .route("/scim/v2/Users/{id}", get(scim::users_get).put(scim::users_replace).patch(scim::users_patch).delete(scim::users_delete))
        .route("/scim/v2/Groups", get(scim::groups_list).post(scim::groups_create))
        .route("/scim/v2/Groups/{id}", get(scim::groups_get).put(scim::groups_replace).patch(scim::groups_patch).delete(scim::groups_delete))
        .route("/sign-up-open", get(auth::sign_up_open))
        .route("/login-look/{slug}", get(themes::login_look))
        .route("/login-image/{company}/{id}", get(themes::login_image))
        .route("/auth/forgot", post(auth::forgot))
        .route("/auth/reset", post(auth::reset))
        .route("/me", get(auth::me))
        .route("/meta", get(web::meta))
        .route("/openapi.json", get(openapi::document))
        .route("/dashboard", get(reports::dashboard))
        .route("/reports/{name}", get(reports::run))
        .route("/reports/{name}/export.csv", get(reports::export))
        .route("/admin/invites", post(auth::create_invite))
        .route("/admin/email-accounts", get(mailbox::list).post(mailbox::create))
        .route("/admin/email-accounts/{id}", axum::routing::put(mailbox::update).delete(mailbox::remove))
        .route("/admin/email-accounts/{id}/connect", post(mailbox::connect))
        .route("/admin/email-accounts/{id}/default", post(mailbox::make_default))
        .route("/admin/email-accounts/{id}/test", post(mailbox::test))
        .route("/admin/email-routes", axum::routing::put(mailbox::set_route))
        .route("/email-templates/variables/{resource}", get(emailing::list_variables))
        .route("/email-templates/{id}/preview", get(emailing::preview))
        .route("/email-templates/{id}/preview.html", get(emailing::preview_page))
        .route("/mailbox/callback", get(mailbox::callback))
        .route("/service/board", get(fieldwork::board))
        .route("/manufacturing/board", get(promise::board))
        .route("/guided/queue", get(guided::queue))
        .route("/guided/pick/{id}", get(guided::next).post(guided::pick))
        .route("/guided/put-away", get(guided::put_away_list))
        .route("/guided/move", post(guided::move_stock))
        .route("/admin/users", get(users::list))
        .route("/admin/users/managed", post(identity::create))
        .route("/admin/users/import", post(identity::import))
        .route("/admin/users/{id}/set-password", post(identity::set_password))
        .route("/admin/invites/{id}/edit", axum::routing::put(users::edit_invite))
        .route("/admin/domains", get(identity::domains).post(identity::add_domain))
        .route("/admin/domains/{id}", delete(identity::remove_domain))
        .route("/admin/domains/{id}/verify", post(identity::verify_domain))
        .route("/admin/scim", get(scim::settings_get).put(scim::settings_put))
        .route("/admin/scim/token", post(scim::token_new).delete(scim::token_revoke))
        .route("/admin/ldap", get(identity::ldap_get).put(identity::ldap_put))
        .route("/admin/ldap/preview", post(identity::ldap_preview))
        .route("/admin/ldap/import", post(identity::ldap_import))
        .route("/admin/users/{id}", axum::routing::put(users::edit).delete(users::delete))
        .route("/admin/users/{id}/reset-password", post(users::reset_password))
        .route("/admin/users/{id}/reset-two-factor", post(users::reset_two_factor))
        .route("/admin/invites/{id}", delete(users::cancel_invite))
        .route("/admin/company/copy", post(company_copy::copy))
        .route("/admin/company/delete", post(company_copy::delete))
        .route("/admin/access", get(tenants::access).put(tenants::set_access))
        .route("/admin/login-link", axum::routing::put(themes::set_login_link))
        .route("/admin/themes", get(themes::list).post(themes::create))
        .route("/admin/themes/{id}", axum::routing::put(themes::update).delete(themes::remove))
        .route("/outstanding/{res}", get(reports::outstanding))
        .route("/favourites", axum::routing::put(users::save_favourites))
        .route("/list-widths/{res}", axum::routing::put(users::save_list_widths))
        .route("/privacy/search", get(privacy::search))
        .route("/privacy/{kind}/{id}", get(privacy::export))
        .route("/privacy/{kind}/{id}/erase", post(privacy::erase))
        .route("/similar/{res}", get(tidy::similar))
        .route("/print-agent/jobs", get(printing::next_jobs))
        .route("/print-agent/jobs/{id}/pdf", get(printing::job_pdf))
        .route("/print-agent/jobs/{id}/done", post(printing::job_done))
        .route("/admin/tokens", post(auth::create_api_token))
        .route("/admin/export", get(crud::export_all))
        .route("/r/{res}", get(crud::list).post(crud::create))
        .route("/r/{res}/lookup", get(crud::lookup))
        .route("/r/{res}/export.csv", get(crud::export_csv))
        .route("/r/{res}/import", post(crud::import_csv))
        .route("/r/{res}/actions/{action}", post(actions::run_collection))
        .route("/r/{res}/{id}", get(crud::get).put(crud::update).merge(delete(crud::delete)))
        .route("/r/{res}/{id}/actions/{action}", post(actions::run))
        .route("/opening/status", get(opening::status))
        .route("/opening/{kind}", post(opening::load))
        .route("/getting-started", get(opening::getting_started))
        .route("/getting-started/dismiss", post(opening::dismiss_setup))
        .route("/r/sales_orders/{id}/stock", get(orders::order_stock))
        .route("/search", get(explore::search))
        .route("/r/{res}/{id}/related", get(explore::related))
        .route("/r/{res}/{id}/history", get(crud::history))
        .route("/r/{res}/{id}/notes", post(crud::add_note))
        .route("/r/{res}/{id}/attachments", get(files::list).post(files::upload))
        .route("/attachments/{id}", get(files::download).merge(delete(files::remove)))
        .layer(axum::middleware::from_fn_with_state(state.clone(), web::rate_limit));
    Router::new()
        .nest("/api", api)
        .route("/healthz", get(web::healthz))
        .fallback(web::assets)
        .layer(axum::middleware::from_fn(web::security_headers))
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(tower_http::limit::RequestBodyLimitLayer::new(8 * 1024 * 1024))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(tower_http::trace::TraceLayer::new_for_http())
        // A bug in one request answers that request with an error and leaves everything else running.
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .with_state(state)
}
