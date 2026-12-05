use std::collections::HashMap;
use std::path::Path;

use opc_types::{ExternalDbConfig, ExternalDbEngine};

const PASSWORD_MASK: &str = "••••••••";

fn read_ds_env(key: &str) -> Option<String> {
    for prefix in ["DATASOURCE_HOTEL_DBS_", "DATASOURCE_HOTEL_SUNRIGHT_"] {
        let full = format!("{prefix}{key}");
        if let Ok(val) = std::env::var(&full) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_engine(raw: Option<String>) -> ExternalDbEngine {
    match raw
        .as_deref()
        .map(str::trim)
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("postgresql") | Some("postgres") => ExternalDbEngine::Postgresql,
        Some("mysql") => ExternalDbEngine::Mysql,
        _ => ExternalDbEngine::Sqlserver,
    }
}

fn engine_str(engine: ExternalDbEngine) -> &'static str {
    match engine {
        ExternalDbEngine::Sqlserver => "sqlserver",
        ExternalDbEngine::Postgresql => "postgresql",
        ExternalDbEngine::Mysql => "mysql",
    }
}

fn default_port(engine: ExternalDbEngine) -> u16 {
    match engine {
        ExternalDbEngine::Sqlserver => 1433,
        ExternalDbEngine::Postgresql => 5432,
        ExternalDbEngine::Mysql => 3306,
    }
}

/// Load external datasource configuration from environment variables
/// (`DATASOURCE_HOTEL_DBS_*` with alias fallback `DATASOURCE_HOTEL_SUNRIGHT_*`).
/// Returns `None` if `host`, `database`, or `user` is not configured.
pub fn load_external_db_config_from_env() -> Option<ExternalDbConfig> {
    let engine = parse_engine(read_ds_env("ENGINE"));
    let host = read_ds_env("HOST")?;
    let database = read_ds_env("DATABASE")?;
    let user = read_ds_env("USER")?;
    let port = read_ds_env("PORT")
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(|| default_port(engine));
    let password = read_ds_env("PASSWORD");
    let encrypt = read_ds_env("ENCRYPT")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let trust_server_certificate = read_ds_env("TRUST_CERT")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(true);

    Some(ExternalDbConfig {
        engine,
        host,
        port,
        database,
        user,
        password_masked: Some(if password.is_some() {
            PASSWORD_MASK.into()
        } else {
            String::new()
        }),
        password,
        encrypt,
        trust_server_certificate,
        is_configured: Some(true),
    })
}

/// Strip plaintext password and populate `password_masked` and `is_configured` for API responses.
pub fn sanitize_external_db_config(cfg: &ExternalDbConfig) -> ExternalDbConfig {
    let has_pw = cfg
        .password
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let is_configured = !cfg.host.trim().is_empty()
        && !cfg.database.trim().is_empty()
        && !cfg.user.trim().is_empty();

    let mut sanitized = cfg.clone();
    sanitized.password = None;
    sanitized.password_masked = Some(if has_pw {
        PASSWORD_MASK.into()
    } else {
        String::new()
    });
    sanitized.is_configured = Some(is_configured);
    sanitized
}

/// Persist external datasource configuration keys to a `.env` file while preserving unrelated lines.
pub fn persist_external_db_config_to_env(
    path: &Path,
    cfg: &ExternalDbConfig,
) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let mut updates: Vec<(&'static str, String)> = vec![
        ("DATASOURCE_HOTEL_DBS_ENGINE", engine_str(cfg.engine).into()),
        ("DATASOURCE_HOTEL_DBS_HOST", cfg.host.trim().to_string()),
        ("DATASOURCE_HOTEL_DBS_PORT", cfg.port.to_string()),
        (
            "DATASOURCE_HOTEL_DBS_DATABASE",
            cfg.database.trim().to_string(),
        ),
        ("DATASOURCE_HOTEL_DBS_USER", cfg.user.trim().to_string()),
        ("DATASOURCE_HOTEL_DBS_ENCRYPT", cfg.encrypt.to_string()),
        (
            "DATASOURCE_HOTEL_DBS_TRUST_CERT",
            cfg.trust_server_certificate.to_string(),
        ),
    ];

    if let Some(pw) = cfg
        .password
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != PASSWORD_MASK)
    {
        updates.push(("DATASOURCE_HOTEL_DBS_PASSWORD", pw.to_string()));
    }

    let update_map: HashMap<&str, String> = updates.iter().cloned().collect();
    let existing = if path.exists() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };

    let mut out_lines: Vec<String> = Vec::new();
    let mut seen: HashMap<String, bool> = HashMap::new();

    for line in existing.lines() {
        let trimmed = line.trim_start();
        let uncommented = trimmed.strip_prefix('#').map(str::trim_start).unwrap_or(trimmed);
        if let Some((raw_key, _)) = uncommented.split_once('=') {
            let key = raw_key.trim();
            if let Some(val) = update_map.get(key) {
                out_lines.push(format!("{key}={val}"));
                seen.insert(key.to_string(), true);
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    for (key, val) in updates {
        if !seen.contains_key(key) {
            out_lines.push(format!("{key}={val}"));
        }
    }

    let mut final_content = out_lines.join("\n");
    if !final_content.ends_with('\n') {
        final_content.push('\n');
    }
    std::fs::write(path, final_content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_hides_password_and_sets_mask() {
        let cfg = ExternalDbConfig {
            engine: ExternalDbEngine::Sqlserver,
            host: "10.0.0.5".into(),
            port: 1433,
            database: "hotel_dbs".into(),
            user: "sa".into(),
            password: Some("SuperSecret123".into()),
            password_masked: None,
            encrypt: false,
            trust_server_certificate: true,
            is_configured: None,
        };
        let sanitized = sanitize_external_db_config(&cfg);
        assert!(sanitized.password.is_none());
        assert_eq!(sanitized.password_masked.as_deref(), Some("••••••••"));
        assert_eq!(sanitized.is_configured, Some(true));
    }

    #[test]
    fn persist_to_temp_env_updates_and_preserves_other_keys() {
        let dir = std::env::temp_dir().join(format!(
            "aiopc_env_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let env_path = dir.join(".env");
        std::fs::write(
            &env_path,
            "PORT=8000\nDATASOURCE_HOTEL_DBS_HOST=old-host\nJWT_SECRET=keep-me\n",
        )
        .unwrap();

        let cfg = ExternalDbConfig {
            engine: ExternalDbEngine::Postgresql,
            host: "db.internal".into(),
            port: 5432,
            database: "crm_db".into(),
            user: "crm_user".into(),
            password: Some("pw_new".into()),
            password_masked: None,
            encrypt: true,
            trust_server_certificate: false,
            is_configured: Some(true),
        };
        persist_external_db_config_to_env(&env_path, &cfg).unwrap();

        let saved = std::fs::read_to_string(&env_path).unwrap();
        assert!(saved.contains("PORT=8000"));
        assert!(saved.contains("JWT_SECRET=keep-me"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_ENGINE=postgresql"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_HOST=db.internal"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_PORT=5432"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_DATABASE=crm_db"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_USER=crm_user"));
        assert!(saved.contains("DATASOURCE_HOTEL_DBS_PASSWORD=pw_new"));
        assert!(!saved.contains("old-host"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
