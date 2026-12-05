//! Core domain logic for AI-OPC:
//! - Governance (PermissionMatrix L0-L6, Risk R0-R4, ToolGateway, AuditLog)
//! - Auth & RBAC (JWT, bcrypt, TOTP)
//! - Founder Command Parser & Executor
//! - Agent Worker & Task State Machine

pub mod auth;
pub mod commands;
pub mod drivers;
pub mod governance;
pub mod inbound;
pub mod reasoner;
pub mod scheduler;
pub mod worker;

pub use auth::{
    default_rbac_matrix, generate_totp_secret, hash_password, role_from_claims, sign_jwt,
    verify_jwt, verify_password, verify_totp_code, AuthError, Claims,
};
pub use commands::{
    execute_founder_command, parse_founder_command, CommandExecutionResult, ParsedCommand,
};
pub use drivers::{DriverContext, LiveExternalDbExecutor, ToolDriver};
pub use governance::{has_sufficient_permission, required_permission_for_risk, ToolGateway};
pub use inbound::{spawn_telegram_inbound, spawn_zalo_bot_inbound, InboundContext};
pub use scheduler::{generate_weekly_report_text, spawn_scheduler, SchedulerContext};
pub use worker::{spawn_agent_worker, WorkerContext};
