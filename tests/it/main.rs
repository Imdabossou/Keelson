//! End-to-end tests through the real HTTP router against a real PostgreSQL.
//! Needs TEST_DATABASE_URL (unprivileged role) and TEST_DATABASE_ADMIN_URL (owner role); see README.
mod access;
mod accounting;
mod automation;
mod builder;
mod contracts;
mod extras;
mod factory;
mod limits;
mod depth;
mod edi_transport;
mod external;
mod flows;
mod making;
mod operations;
mod planning;
mod platform;
mod platform2;
mod processes;
mod random_walk;
mod rti;
mod security;
mod settlement;
mod support;
mod uk;
mod warehouse;
mod workflow;
