use std::collections::{HashMap, HashSet};

use chrono::{Duration as ChronoDuration, NaiveDate, NaiveDateTime};
use opc_types::{ExternalDbConfig, ExternalDbEngine};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{Column, Connection, PgConnection, Row, TypeInfo};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Query};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::query_builder::{
    build_count_query, build_delete_query, build_insert_query, build_select_query,
    build_update_query, extract_table_name, BuiltQuery, SqlDialect, SqlParam,
};
use super::whitelist::{assert_whitelisted, lookup_hotel_whitelist, TableSchemaRule};

const QUERY_TIMEOUT_SECS: u64 = 15;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSchemaInfo {
    pub column_name: String,
    pub data_type: String,
    pub is_nullable: bool,
    pub max_length: Option<i64>,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableSchemaInfo {
    pub table_name: String,
    pub table_type: String,
    pub columns: Vec<ColumnSchemaInfo>,
}

pub async fn connect_sqlserver(
    cfg: &ExternalDbConfig,
) -> Result<Client<Compat<TcpStream>>, String> {
    let mut config = Config::new();
    config.host(cfg.host.trim());
    config.port(cfg.port);
    config.database(cfg.database.trim());
    config.authentication(AuthMethod::sql_server(
        cfg.user.trim(),
        cfg.password.as_deref().unwrap_or(""),
    ));
    if cfg.encrypt {
        config.encryption(EncryptionLevel::Required);
    } else {
        config.encryption(EncryptionLevel::Off);
    }
    if cfg.trust_server_certificate {
        config.trust_cert();
    }

    let addr = format!("{}:{}", cfg.host.trim(), cfg.port);
    let tcp = TcpStream::connect(&addr)
        .await
        .map_err(|e| format!("SQL Server TCP connect error ({addr}): {e}"))?;
    tcp.set_nodelay(true).ok();

    Client::connect(config, tcp.compat_write())
        .await
        .map_err(|e| format!("SQL Server TDS handshake error: {e}"))
}

pub async fn connect_postgres(cfg: &ExternalDbConfig) -> Result<PgConnection, String> {
    use sqlx::postgres::{PgConnectOptions, PgSslMode};

    let ssl_mode = if !cfg.encrypt {
        PgSslMode::Prefer
    } else if cfg.trust_server_certificate {
        PgSslMode::Require
    } else {
        PgSslMode::VerifyCa
    };

    let opts = PgConnectOptions::new()
        .host(cfg.host.trim())
        .port(cfg.port)
        .username(cfg.user.trim())
        .password(cfg.password.as_deref().unwrap_or(""))
        .database(cfg.database.trim())
        .ssl_mode(ssl_mode);

    PgConnection::connect_with(&opts)
        .await
        .map_err(|e| format!("PostgreSQL connect error: {e}"))
}

fn tiberius_date_to_string(days_since_0001: u32) -> String {
    NaiveDate::from_num_days_from_ce_opt(days_since_0001 as i32 + 1)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| days_since_0001.to_string())
}

fn tiberius_datetime_to_string(days_since_1900: i32, sec_fragments_300: u32) -> String {
    let Some(base) = NaiveDate::from_ymd_opt(1900, 1, 1).and_then(|d| d.and_hms_opt(0, 0, 0)) else {
        return format!("{days_since_1900}");
    };
    let millis = (sec_fragments_300 as i64 * 1000) / 300;
    let dt: NaiveDateTime =
        base + ChronoDuration::days(days_since_1900 as i64) + ChronoDuration::milliseconds(millis);
    dt.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn column_data_to_json(col: ColumnData<'_>) -> Value {
    match col {
        ColumnData::U8(Some(v)) => Value::Number(v.into()),
        ColumnData::I16(Some(v)) => Value::Number(v.into()),
        ColumnData::I32(Some(v)) => Value::Number(v.into()),
        ColumnData::I64(Some(v)) => Value::Number(v.into()),
        ColumnData::F32(Some(v)) => serde_json::Number::from_f64(v as f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ColumnData::F64(Some(v)) => serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ColumnData::Bit(Some(v)) => Value::Bool(v),
        ColumnData::String(Some(s)) => Value::String(s.into_owned()),
        ColumnData::Guid(Some(g)) => Value::String(g.to_string()),
        ColumnData::Numeric(Some(n)) => serde_json::Number::from_f64(f64::from(n))
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(n.to_string())),
        ColumnData::Date(Some(d)) => Value::String(tiberius_date_to_string(d.days())),
        ColumnData::DateTime(Some(dt)) => {
            tiberius_datetime_to_string(dt.days(), dt.seconds_fragments()).into()
        }
        ColumnData::SmallDateTime(Some(dt)) => {
            let base = NaiveDate::from_ymd_opt(1900, 1, 1).and_then(|d| d.and_hms_opt(0, 0, 0));
            match base {
                Some(b) => {
                    let res = b
                        + ChronoDuration::days(dt.days() as i64)
                        + ChronoDuration::minutes(dt.seconds_fragments() as i64);
                    Value::String(res.format("%Y-%m-%dT%H:%M:%S").to_string())
                }
                None => Value::Null,
            }
        }
        ColumnData::DateTime2(Some(dt2)) => {
            let date_str = tiberius_date_to_string(dt2.date().days());
            let t = dt2.time();
            let total_secs = t.increments() / 10u64.pow(t.scale() as u32);
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            Value::String(format!("{date_str}T{h:02}:{m:02}:{s:02}"))
        }
        ColumnData::DateTimeOffset(Some(dto)) => {
            let dt2 = dto.datetime2();
            let date_str = tiberius_date_to_string(dt2.date().days());
            let t = dt2.time();
            let total_secs = t.increments() / 10u64.pow(t.scale() as u32);
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            Value::String(format!("{date_str}T{h:02}:{m:02}:{s:02}"))
        }
        ColumnData::Time(Some(t)) => {
            let total_secs = t.increments() / 10u64.pow(t.scale() as u32);
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            Value::String(format!("{h:02}:{m:02}:{s:02}"))
        }
        ColumnData::Binary(Some(b)) => Value::String(format!("<binary {} bytes>", b.len())),
        ColumnData::Xml(Some(x)) => Value::String(format!("{x:?}")),
        _ => Value::Null,
    }
}

fn tiberius_row_to_json(row: tiberius::Row) -> Value {
    let names: Vec<String> = row.columns().iter().map(|c| c.name().to_string()).collect();
    let mut obj = Map::new();
    for (idx, col) in row.into_iter().enumerate() {
        let name = names
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("col_{idx}"));
        obj.insert(name, column_data_to_json(col));
    }
    Value::Object(obj)
}

fn pg_row_to_json(row: &sqlx::postgres::PgRow) -> Value {
    let mut obj = Map::new();
    for (idx, col) in row.columns().iter().enumerate() {
        let name = col.name().to_string();
        let type_name = col.type_info().name().to_uppercase();
        let val = match type_name.as_str() {
            "BOOL" => row
                .try_get::<Option<bool>, _>(idx)
                .ok()
                .flatten()
                .map(Value::Bool)
                .unwrap_or(Value::Null),
            "INT2" => row
                .try_get::<Option<i16>, _>(idx)
                .ok()
                .flatten()
                .map(|v| Value::Number(v.into()))
                .unwrap_or(Value::Null),
            "INT4" => row
                .try_get::<Option<i32>, _>(idx)
                .ok()
                .flatten()
                .map(|v| Value::Number(v.into()))
                .unwrap_or(Value::Null),
            "INT8" => row
                .try_get::<Option<i64>, _>(idx)
                .ok()
                .flatten()
                .map(|v| Value::Number(v.into()))
                .unwrap_or(Value::Null),
            "FLOAT4" => row
                .try_get::<Option<f32>, _>(idx)
                .ok()
                .flatten()
                .and_then(|v| serde_json::Number::from_f64(v as f64))
                .map(Value::Number)
                .unwrap_or(Value::Null),
            "FLOAT8" => row
                .try_get::<Option<f64>, _>(idx)
                .ok()
                .flatten()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            "JSON" | "JSONB" => row
                .try_get::<Option<Value>, _>(idx)
                .ok()
                .flatten()
                .unwrap_or(Value::Null),
            "UUID" => row
                .try_get::<Option<sqlx::types::Uuid>, _>(idx)
                .ok()
                .flatten()
                .map(|u| Value::String(u.to_string()))
                .unwrap_or(Value::Null),
            "DATE" => row
                .try_get::<Option<NaiveDate>, _>(idx)
                .ok()
                .flatten()
                .map(|d| Value::String(d.format("%Y-%m-%d").to_string()))
                .unwrap_or(Value::Null),
            "TIMESTAMP" => row
                .try_get::<Option<NaiveDateTime>, _>(idx)
                .ok()
                .flatten()
                .map(|dt| Value::String(dt.format("%Y-%m-%dT%H:%M:%S").to_string()))
                .unwrap_or(Value::Null),
            "TIMESTAMPTZ" => row
                .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(idx)
                .ok()
                .flatten()
                .map(|dt| Value::String(dt.to_rfc3339()))
                .unwrap_or(Value::Null),
            _ => row
                .try_get::<Option<String>, _>(idx)
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
        };
        obj.insert(name, val);
    }
    Value::Object(obj)
}

async fn run_mssql_select(
    client: &mut Client<Compat<TcpStream>>,
    built: &BuiltQuery,
) -> Result<Vec<Value>, String> {
    let mut q = Query::new(&built.sql);
    for p in &built.params {
        match p {
            SqlParam::Null => q.bind(Option::<&str>::None),
            SqlParam::Bool(b) => q.bind(*b),
            SqlParam::Int(i) => q.bind(*i),
            SqlParam::Float(f) => q.bind(*f),
            SqlParam::Text(s) => q.bind(s.as_str()),
        }
    }
    let rows = q
        .query(client)
        .await
        .map_err(|e| format!("SQL Server query error: {e}"))?
        .into_first_result()
        .await
        .map_err(|e| format!("SQL Server result error: {e}"))?;
    Ok(rows.into_iter().map(tiberius_row_to_json).collect())
}

async fn run_mssql_exec(
    client: &mut Client<Compat<TcpStream>>,
    built: &BuiltQuery,
) -> Result<u64, String> {
    let mut q = Query::new(&built.sql);
    for p in &built.params {
        match p {
            SqlParam::Null => q.bind(Option::<&str>::None),
            SqlParam::Bool(b) => q.bind(*b),
            SqlParam::Int(i) => q.bind(*i),
            SqlParam::Float(f) => q.bind(*f),
            SqlParam::Text(s) => q.bind(s.as_str()),
        }
    }
    let res = q
        .execute(client)
        .await
        .map_err(|e| format!("SQL Server execute error: {e}"))?;
    Ok(res.total())
}

fn bind_pg_params<'q>(
    mut query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    params: &'q [SqlParam],
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    for p in params {
        query = match p {
            SqlParam::Null => query.bind(Option::<String>::None),
            SqlParam::Bool(b) => query.bind(*b),
            SqlParam::Int(i) => query.bind(*i),
            SqlParam::Float(f) => query.bind(*f),
            SqlParam::Text(s) => query.bind(s.as_str()),
        };
    }
    query
}

async fn run_pg_select(conn: &mut PgConnection, built: &BuiltQuery) -> Result<Vec<Value>, String> {
    let q = bind_pg_params(sqlx::query(&built.sql), &built.params);
    let rows = q
        .fetch_all(conn)
        .await
        .map_err(|e| format!("PostgreSQL query error: {e}"))?;
    Ok(rows.iter().map(pg_row_to_json).collect())
}

async fn run_pg_exec(conn: &mut PgConnection, built: &BuiltQuery) -> Result<u64, String> {
    let q = bind_pg_params(sqlx::query(&built.sql), &built.params);
    let res = q
        .execute(conn)
        .await
        .map_err(|e| format!("PostgreSQL execute error: {e}"))?;
    Ok(res.rows_affected())
}

fn build_schema_from_rows(
    table_rows: Vec<Value>,
    col_rows: Vec<Value>,
    pk_rows: Vec<Value>,
) -> Vec<TableSchemaInfo> {
    let mut pk_map: HashMap<String, HashSet<String>> = HashMap::new();
    for r in pk_rows {
        let t = r["tableName"].as_str().unwrap_or("");
        let c = r["columnName"].as_str().unwrap_or("");
        if !t.is_empty() && !c.is_empty() {
            pk_map.entry(t.to_string()).or_default().insert(c.to_string());
        }
    }

    let mut cols_by_table: HashMap<String, Vec<ColumnSchemaInfo>> = HashMap::new();
    for c in col_rows {
        let t = c["tableName"].as_str().unwrap_or("").to_string();
        let col_name = c["columnName"].as_str().unwrap_or("").to_string();
        if t.is_empty() || col_name.is_empty() {
            continue;
        }
        let is_pk = pk_map
            .get(&t)
            .map(|set| set.contains(&col_name))
            .unwrap_or(false);
        cols_by_table.entry(t).or_default().push(ColumnSchemaInfo {
            column_name: col_name,
            data_type: c["dataType"].as_str().unwrap_or("unknown").to_string(),
            is_nullable: c["isNullable"].as_str() == Some("YES"),
            max_length: c["maxLength"].as_i64(),
            is_primary_key: is_pk,
        });
    }

    table_rows
        .into_iter()
        .filter_map(|t| {
            let name = t["tableName"].as_str()?.to_string();
            let ttype = t["tableType"].as_str().unwrap_or("BASE TABLE").to_string();
            let columns = cols_by_table.remove(&name).unwrap_or_default();
            Some(TableSchemaInfo {
                table_name: name,
                table_type: ttype,
                columns,
            })
        })
        .collect()
}

/// Inspect `INFORMATION_SCHEMA` of the configured external SQL Server or PostgreSQL database.
pub async fn describe_external_schema(
    cfg: &ExternalDbConfig,
) -> Result<Vec<TableSchemaInfo>, String> {
    let tables_sql = "SELECT TABLE_NAME AS tableName, TABLE_TYPE AS tableType \
        FROM INFORMATION_SCHEMA.TABLES \
        WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_NAME <> 'sysdiagrams' \
        ORDER BY TABLE_NAME ASC";
    let cols_sql = "SELECT TABLE_NAME AS tableName, COLUMN_NAME AS columnName, DATA_TYPE AS dataType, \
        IS_NULLABLE AS isNullable, CAST(CHARACTER_MAXIMUM_LENGTH AS BIGINT) AS maxLength \
        FROM INFORMATION_SCHEMA.COLUMNS \
        ORDER BY TABLE_NAME, ORDINAL_POSITION";
    let pk_sql = "SELECT kcu.TABLE_NAME AS tableName, kcu.COLUMN_NAME AS columnName \
        FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc \
        JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu \
          ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME \
         AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA \
        WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'";

    let fut = async {
        match cfg.engine {
            ExternalDbEngine::Sqlserver => {
                let mut client = connect_sqlserver(cfg).await?;
                let tables = run_mssql_select(
                    &mut client,
                    &BuiltQuery {
                        sql: tables_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await?;
                let cols = run_mssql_select(
                    &mut client,
                    &BuiltQuery {
                        sql: cols_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await?;
                let pks = run_mssql_select(
                    &mut client,
                    &BuiltQuery {
                        sql: pk_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await
                .unwrap_or_default();
                Ok(build_schema_from_rows(tables, cols, pks))
            }
            ExternalDbEngine::Postgresql => {
                let mut conn = connect_postgres(cfg).await?;
                let pg_tables_sql = "SELECT table_name AS \"tableName\", table_type AS \"tableType\" \
                    FROM information_schema.tables \
                    WHERE table_schema = 'public' AND table_type = 'BASE TABLE' \
                    ORDER BY table_name ASC";
                let pg_cols_sql = "SELECT table_name AS \"tableName\", column_name AS \"columnName\", \
                    data_type AS \"dataType\", is_nullable AS \"isNullable\", \
                    CAST(character_maximum_length AS BIGINT) AS \"maxLength\" \
                    FROM information_schema.columns \
                    WHERE table_schema = 'public' \
                    ORDER BY table_name, ordinal_position";
                let pg_pk_sql = "SELECT kcu.table_name AS \"tableName\", kcu.column_name AS \"columnName\" \
                    FROM information_schema.table_constraints tc \
                    JOIN information_schema.key_column_usage kcu \
                      ON tc.constraint_name = kcu.constraint_name \
                     AND tc.table_schema = kcu.table_schema \
                    WHERE tc.constraint_type = 'PRIMARY KEY' AND tc.table_schema = 'public'";
                let tables = run_pg_select(
                    &mut conn,
                    &BuiltQuery {
                        sql: pg_tables_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await?;
                let cols = run_pg_select(
                    &mut conn,
                    &BuiltQuery {
                        sql: pg_cols_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await?;
                let pks = run_pg_select(
                    &mut conn,
                    &BuiltQuery {
                        sql: pg_pk_sql.into(),
                        params: vec![],
                        where_count: 0,
                    },
                )
                .await
                .unwrap_or_default();
                Ok(build_schema_from_rows(tables, cols, pks))
            }
            ExternalDbEngine::Mysql => {
                Err("MySQL query execution is not supported yet; use sqlserver or postgresql.".into())
            }
        }
    };

    tokio::time::timeout(std::time::Duration::from_secs(QUERY_TIMEOUT_SECS), fut)
        .await
        .map_err(|_| format!("Schema introspection timeout ({QUERY_TIMEOUT_SECS}s)"))?
}

async fn resolve_table_rule(
    cfg: &ExternalDbConfig,
    table: &str,
    operation: &str,
    strict_hotel_whitelist: bool,
) -> Result<(String, TableSchemaRule), String> {
    if strict_hotel_whitelist {
        let rule = assert_whitelisted(table, operation)?;
        return Ok((table.to_string(), rule));
    }
    if let Some(rule) = lookup_hotel_whitelist(table) {
        let op_lower = operation.trim().to_lowercase();
        let allowed = rule.allowed_operations.iter().any(|o| o == &op_lower)
            || ((op_lower == "count" || op_lower == "aggregate")
                && rule.allowed_operations.iter().any(|o| o == "select"));
        if !allowed {
            return Err(format!(
                "Thao tác \"{operation}\" không được phép trên bảng \"{table}\"."
            ));
        }
        return Ok((table.to_string(), rule));
    }

    let schema = describe_external_schema(cfg).await?;
    let found = schema
        .into_iter()
        .find(|t| t.table_name.eq_ignore_ascii_case(table))
        .ok_or_else(|| {
            format!("Bảng \"{table}\" không tồn tại trong database \"{}\".", cfg.database)
        })?;
    let pk = found
        .columns
        .iter()
        .find(|c| c.is_primary_key)
        .map(|c| c.column_name.clone())
        .unwrap_or_else(|| "ID".into());
    let cols: Vec<String> = found.columns.into_iter().map(|c| c.column_name).collect();
    if cols.is_empty() {
        return Err(format!("Bảng \"{}\" không có cột khả dụng.", found.table_name));
    }
    Ok((
        found.table_name,
        TableSchemaRule {
            allowed_operations: vec![
                "select".into(),
                "insert".into(),
                "update".into(),
                "delete".into(),
            ],
            columns: cols,
            primary_key: pk,
        },
    ))
}

fn dialect_for_engine(engine: ExternalDbEngine) -> Result<SqlDialect, String> {
    match engine {
        ExternalDbEngine::Sqlserver => Ok(SqlDialect::SqlServer),
        ExternalDbEngine::Postgresql => Ok(SqlDialect::Postgres),
        ExternalDbEngine::Mysql => {
            Err("MySQL query execution is not supported yet; use sqlserver or postgresql.".into())
        }
    }
}

async fn enrich_hotel_reservations_mssql(
    client: &mut Client<Compat<TcpStream>>,
    rows: &mut [Value],
) {
    let mut company_ids = HashSet::new();
    let mut guest_ids = HashSet::new();
    for r in rows.iter() {
        if let Some(cid) = r["CompanyID"].as_str().filter(|s| !s.is_empty()) {
            company_ids.insert(cid.to_string());
        }
        if let Some(gid) = r["GuestID"].as_str().filter(|s| !s.is_empty()) {
            guest_ids.insert(gid.to_string());
        }
    }

    let mut comp_map: HashMap<String, String> = HashMap::new();
    if !company_ids.is_empty() {
        let cid_vec: Vec<Value> = company_ids.into_iter().map(Value::String).collect();
        let w = serde_json::json!({ "ID": cid_vec });
        let cols = vec!["ID".into(), "Name".into(), "Code".into(), "NameEN".into()];
        if let Ok(q) = build_select_query(SqlDialect::SqlServer, "tbl_Companies", &cols, Some(&w), Some(500)) {
            if let Ok(comps) = run_mssql_select(client, &q).await {
                for c in comps {
                    if let Some(id) = c["ID"].as_str() {
                        let label = c["Name"]
                            .as_str()
                            .or_else(|| c["Code"].as_str())
                            .or_else(|| c["NameEN"].as_str())
                            .unwrap_or("W/I");
                        comp_map.insert(id.to_string(), label.to_string());
                    }
                }
            }
        }
    }

    let mut guest_map: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut nat_ids = HashSet::new();
    if !guest_ids.is_empty() {
        let gid_vec: Vec<Value> = guest_ids.into_iter().map(Value::String).collect();
        let w = serde_json::json!({ "ID": gid_vec });
        let cols = vec![
            "ID".into(),
            "FirstName".into(),
            "LastName".into(),
            "NationalityID".into(),
        ];
        if let Ok(q) = build_select_query(SqlDialect::SqlServer, "tbl_Guests", &cols, Some(&w), Some(500)) {
            if let Ok(guests) = run_mssql_select(client, &q).await {
                for g in guests {
                    if let Some(id) = g["ID"].as_str() {
                        let fn_part = g["FirstName"].as_str().unwrap_or("").trim();
                        let ln_part = g["LastName"].as_str().unwrap_or("").trim();
                        let full_name = format!("{ln_part} {fn_part}").trim().to_string();
                        let nid = g["NationalityID"].as_str().map(str::to_string);
                        if let Some(ref n) = nid {
                            nat_ids.insert(n.clone());
                        }
                        guest_map.insert(id.to_string(), (full_name, nid));
                    }
                }
            }
        }
    }

    let mut nat_map: HashMap<String, String> = HashMap::new();
    if !nat_ids.is_empty() {
        let nid_vec: Vec<Value> = nat_ids.into_iter().map(Value::String).collect();
        let w = serde_json::json!({ "ID": nid_vec });
        let cols = vec!["ID".into(), "Code".into(), "NameEN".into(), "NameVN".into()];
        if let Ok(q) = build_select_query(SqlDialect::SqlServer, "tbl_Nationality", &cols, Some(&w), Some(200)) {
            if let Ok(nats) = run_mssql_select(client, &q).await {
                for n in nats {
                    if let Some(id) = n["ID"].as_str() {
                        let label = n["NameVN"]
                            .as_str()
                            .or_else(|| n["NameEN"].as_str())
                            .or_else(|| n["Code"].as_str())
                            .unwrap_or("");
                        nat_map.insert(id.to_string(), label.to_string());
                    }
                }
            }
        }
    }

    for r in rows.iter_mut() {
        if let Some(obj) = r.as_object_mut() {
            let comp_name = obj
                .get("CompanyID")
                .and_then(Value::as_str)
                .and_then(|cid| comp_map.get(cid))
                .cloned()
                .unwrap_or_else(|| "W/I".into());
            obj.insert("CompanyName".into(), Value::String(comp_name));

            if let Some(gid) = obj.get("GuestID").and_then(Value::as_str).map(str::to_string) {
                if let Some((gname, nid)) = guest_map.get(&gid) {
                    if !gname.is_empty() {
                        obj.insert("GuestName".into(), Value::String(gname.clone()));
                    }
                    if let Some(nat_label) = nid.as_ref().and_then(|n| nat_map.get(n)) {
                        obj.insert("Nationality".into(), Value::String(nat_label.clone()));
                    }
                }
            }
        }
    }
}

/// Execute a parameterized read (`select`, `count`, `aggregate`) against the external datasource.
pub async fn execute_external_read(
    cfg: &ExternalDbConfig,
    params: &Value,
    strict_hotel_whitelist: bool,
) -> Result<Value, String> {
    let dialect = dialect_for_engine(cfg.engine)?;
    let raw_table = extract_table_name(params).ok_or_else(|| {
        "Tham số 'table' là bắt buộc (ví dụ: 'tbl_Reservations', 'tbl_Rooms', 'tbl_Guests').".to_string()
    })?;
    let op = match params["operation"].as_str() {
        Some("count") => "count",
        Some("aggregate") => "aggregate",
        _ => "select",
    };

    let (table, rule) = resolve_table_rule(cfg, &raw_table, op, strict_hotel_whitelist).await?;
    let where_val = params.get("where").filter(|v| !v.is_null());
    let limit = params["limit"].as_u64();

    let built = if op == "count" {
        build_count_query(dialect, &table, &rule.columns, where_val)?
    } else {
        build_select_query(dialect, &table, &rule.columns, where_val, limit)?
    };

    let fut = async {
        match dialect {
            SqlDialect::SqlServer => {
                let mut client = connect_sqlserver(cfg).await?;
                let mut rows = run_mssql_select(&mut client, &built).await?;
                if op != "count" && table == "tbl_Reservations" && !rows.is_empty() {
                    enrich_hotel_reservations_mssql(&mut client, &mut rows).await;
                }
                Ok(Value::Array(rows))
            }
            SqlDialect::Postgres => {
                let mut conn = connect_postgres(cfg).await?;
                let rows = run_pg_select(&mut conn, &built).await?;
                Ok(Value::Array(rows))
            }
        }
    };

    tokio::time::timeout(std::time::Duration::from_secs(QUERY_TIMEOUT_SECS), fut)
        .await
        .map_err(|_| format!("External DB read timeout ({QUERY_TIMEOUT_SECS}s)"))?
}

/// Execute a parameterized write (`insert`, `update`, `delete`) against the external datasource.
pub async fn execute_external_write(
    cfg: &ExternalDbConfig,
    params: &Value,
    strict_hotel_whitelist: bool,
) -> Result<Value, String> {
    let dialect = dialect_for_engine(cfg.engine)?;
    let raw_table = extract_table_name(params).ok_or_else(|| {
        "Tham số 'table' là bắt buộc (ví dụ: 'tbl_Reservations', 'tbl_Guests').".to_string()
    })?;

    let has_data = params.get("data").and_then(Value::as_object).is_some();
    let has_where = params.get("where").and_then(Value::as_object).is_some();
    let op = match params["operation"]
        .as_str()
        .map(str::trim)
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("insert") => "insert",
        Some("update") => "update",
        Some("delete") => "delete",
        Some(other) => {
            return Err(format!(
                "Tool write chỉ nhận operation insert/update/delete, nhận được: {other}"
            ));
        }
        None if has_data && !has_where => "insert",
        None => "update",
    };

    let (table, rule) = resolve_table_rule(cfg, &raw_table, op, strict_hotel_whitelist).await?;

    let built = match op {
        "insert" => {
            let data = params
                .get("data")
                .and_then(Value::as_object)
                .ok_or_else(|| "Thiếu object 'data' cho thao tác insert.".to_string())?;
            build_insert_query(dialect, &table, &rule.columns, data)?
        }
        "update" => {
            let data = params
                .get("data")
                .and_then(Value::as_object)
                .ok_or_else(|| "Thiếu object 'data' cho thao tác update.".to_string())?;
            let where_val = params.get("where").filter(|v| !v.is_null());
            build_update_query(dialect, &table, &rule.columns, data, where_val)?
        }
        "delete" => {
            let where_val = params.get("where").filter(|v| !v.is_null());
            build_delete_query(dialect, &table, &rule.columns, where_val)?
        }
        _ => unreachable!(),
    };

    let fut = async {
        let affected = match dialect {
            SqlDialect::SqlServer => {
                let mut client = connect_sqlserver(cfg).await?;
                run_mssql_exec(&mut client, &built).await?
            }
            SqlDialect::Postgres => {
                let mut conn = connect_postgres(cfg).await?;
                run_pg_exec(&mut conn, &built).await?
            }
        };
        Ok(serde_json::json!({
            "affectedRows": affected,
            "table": table,
            "operation": op
        }))
    };

    tokio::time::timeout(std::time::Duration::from_secs(QUERY_TIMEOUT_SECS), fut)
        .await
        .map_err(|_| format!("External DB write timeout ({QUERY_TIMEOUT_SECS}s)"))?
}

/// Count base tables in `INFORMATION_SCHEMA.TABLES` for connection test diagnostics.
pub async fn count_external_tables(cfg: &ExternalDbConfig) -> Option<u64> {
    match cfg.engine {
        ExternalDbEngine::Sqlserver => {
            let mut client = connect_sqlserver(cfg).await.ok()?;
            let q = BuiltQuery {
                sql: "SELECT COUNT(*) AS total FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_TYPE = 'BASE TABLE'".into(),
                params: vec![],
                where_count: 0,
            };
            let rows = run_mssql_select(&mut client, &q).await.ok()?;
            rows.first().and_then(|r| r["total"].as_u64())
        }
        ExternalDbEngine::Postgresql => {
            let mut conn = connect_postgres(cfg).await.ok()?;
            let q = BuiltQuery {
                sql: "SELECT COUNT(*)::BIGINT AS total FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE'".into(),
                params: vec![],
                where_count: 0,
            };
            let rows = run_pg_select(&mut conn, &q).await.ok()?;
            rows.first().and_then(|r| r["total"].as_u64())
        }
        ExternalDbEngine::Mysql => None,
    }
}
