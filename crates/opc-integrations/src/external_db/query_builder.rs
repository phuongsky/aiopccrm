use chrono::{Datelike, Local, NaiveDate};
use serde_json::{Map, Value};

use super::whitelist::filter_to_allowed_columns;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    SqlServer,
    Postgres,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SqlParam {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

#[derive(Debug, Clone)]
pub struct BuiltQuery {
    pub sql: String,
    pub params: Vec<SqlParam>,
    pub where_count: usize,
}

/// Strictly validate an SQL identifier (`^[A-Za-z_][A-Za-z0-9_]*$`) and quote it for the dialect.
pub fn quote_ident(dialect: SqlDialect, ident: &str) -> Result<String, String> {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return Err("Empty SQL identifier is not allowed".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!("Unsafe SQL identifier rejected: \"{ident}\""));
    }
    Ok(match dialect {
        SqlDialect::SqlServer => format!("[{ident}]"),
        SqlDialect::Postgres => format!("\"{ident}\""),
    })
}

pub fn placeholder(dialect: SqlDialect, idx: usize) -> String {
    match dialect {
        SqlDialect::SqlServer => format!("@P{idx}"),
        SqlDialect::Postgres => format!("${idx}"),
    }
}

pub fn is_date_column(col: &str) -> bool {
    let lower = col.to_lowercase();
    lower.contains("date")
        || lower.contains("birthday")
        || lower.contains("day")
        || lower.starts_with("from")
        || lower.starts_with("to")
}

pub fn is_guid(val: &str) -> bool {
    let s = val.trim();
    if s.len() != 36 {
        return false;
    }
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.and_then(|d| d.pred_opt()).map(|d| d.day()).unwrap_or(30)
}

fn format_ymd_int(year: i32, month: u32, day: u32) -> Option<i64> {
    NaiveDate::from_ymd_opt(year, month, day)?;
    Some((year as i64) * 10_000 + (month as i64) * 100 + (day as i64))
}

pub fn parse_month_year(val: &str) -> Option<(i64, i64)> {
    let trimmed = val.trim();
    let sep = if trimmed.contains('-') {
        '-'
    } else if trimmed.contains('/') {
        '/'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 2 {
        return None;
    }
    let a = parts[0].parse::<i32>().ok()?;
    let b = parts[1].parse::<i32>().ok()?;
    let (year, month) = if parts[0].len() == 4 && (1..=12).contains(&b) {
        (a, b as u32)
    } else if parts[1].len() == 4 && (1..=12).contains(&a) {
        (b, a as u32)
    } else {
        return None;
    };
    let last_day = days_in_month(year, month);
    let start = format_ymd_int(year, month, 1)?;
    let end = format_ymd_int(year, month, last_day)?;
    Some((start, end))
}

/// Convert date strings on date-like columns into integer `YYYYMMDD` matching Intelio/Sunright conventions.
pub fn convert_date_value(col: &str, val: &Value) -> Value {
    let Some(s) = val.as_str() else {
        return val.clone();
    };
    if !is_date_column(col) {
        return val.clone();
    }
    let trimmed = s.trim();
    let lower = trimmed.to_lowercase();
    if matches!(lower.as_str(), "today" | "now" | "hôm nay" | "nay") {
        let now = Local::now().date_naive();
        if let Some(n) = format_ymd_int(now.year(), now.month(), now.day()) {
            return Value::Number(n.into());
        }
    }

    // YYYY-MM-DD or YYYY/MM/DD or DD/MM/YYYY or DD-MM-YYYY
    let date_part = trimmed.split(['T', ' ']).next().unwrap_or(trimmed);
    let sep = if date_part.contains('-') {
        Some('-')
    } else if date_part.contains('/') {
        Some('/')
    } else {
        None
    };
    if let Some(ch) = sep {
        let parts: Vec<&str> = date_part.split(ch).collect();
        if parts.len() == 3 {
            if let (Ok(p0), Ok(p1), Ok(p2)) = (
                parts[0].parse::<i32>(),
                parts[1].parse::<u32>(),
                parts[2].parse::<i32>(),
            ) {
                if parts[0].len() == 4 && p2 >= 1 && p2 <= 31 {
                    if let Some(n) = format_ymd_int(p0, p1, p2 as u32) {
                        return Value::Number(n.into());
                    }
                } else if parts[2].len() == 4 && p0 >= 1 && p0 <= 31 {
                    if let Some(n) = format_ymd_int(p2, p1, p0 as u32) {
                        return Value::Number(n.into());
                    }
                }
            }
        }
    }

    // 8-digit string '20260901' or N'20260901'
    let stripped = trimmed
        .trim_start_matches(['N', 'n'])
        .trim_matches(['\'', '"']);
    if stripped.len() == 8 && stripped.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = stripped.parse::<i64>() {
            return Value::Number(n.into());
        }
    }

    val.clone()
}

fn json_to_sql_param(val: &Value) -> SqlParam {
    match val {
        Value::Null => SqlParam::Null,
        Value::Bool(b) => SqlParam::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlParam::Int(i)
            } else if let Some(u) = n.as_u64() {
                SqlParam::Int(u as i64)
            } else {
                SqlParam::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => SqlParam::Text(s.clone()),
        other => SqlParam::Text(other.to_string()),
    }
}

fn push_param(dialect: SqlDialect, params: &mut Vec<SqlParam>, p: SqlParam) -> String {
    params.push(p);
    placeholder(dialect, params.len())
}

fn resolve_birthday_mmdd(val: &Value) -> (Option<i64>, Option<String>) {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let lower = trimmed.to_lowercase();
        if lower == "today" || lower == "hôm nay" {
            let now = Local::now().date_naive();
            return (Some((now.month() as i64) * 100 + (now.day() as i64)), None);
        }
        let cleaned = trimmed.trim_start_matches(['%', 'N', 'n', '\'']).trim_end_matches('\'');
        if (2..=4).contains(&cleaned.len()) && cleaned.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(n) = cleaned.parse::<i64>() {
                if n > 0 && n < 10_000 {
                    return (Some(n), None);
                }
            }
        }
        return (None, None);
    }
    if let Some(n) = val.as_i64() {
        if n > 0 && n < 10_000 {
            return (Some(n), None);
        }
    }
    if let Some(obj) = val.as_object() {
        if obj.get("today").and_then(Value::as_bool) == Some(true) {
            let now = Local::now().date_naive();
            return (Some((now.month() as i64) * 100 + (now.day() as i64)), None);
        }
        if let (Some(day), Some(month)) = (
            obj.get("day").and_then(Value::as_i64),
            obj.get("month").and_then(Value::as_i64),
        ) {
            return (Some(month * 100 + day), None);
        }
        if let Some(mmdd) = obj
            .get("monthDay")
            .or_else(|| obj.get("mmdd"))
            .and_then(Value::as_i64)
        {
            return (Some(mmdd), None);
        }
        if let Some(ew) = obj.get("endsWith").and_then(Value::as_str) {
            let t = ew.trim().to_string();
            if !t.is_empty() {
                return (None, Some(t));
            }
        }
    }
    (None, None)
}

/// Build a parameterized `WHERE` clause from smart filter objects, ignoring un-whitelisted columns.
pub fn build_where_clause(
    dialect: SqlDialect,
    raw_where: Option<&Value>,
    allowed_columns: &[String],
    params: &mut Vec<SqlParam>,
) -> Result<(String, usize), String> {
    let Some(where_obj) = raw_where.and_then(Value::as_object) else {
        return Ok((String::new(), 0));
    };

    let mut clauses: Vec<String> = Vec::new();
    let mut applied = 0usize;

    for (key, value) in where_obj {
        if !allowed_columns.iter().any(|c| c == key) {
            continue;
        }

        // Non-GUID ID fallback -> ResCode / Code
        if key == "ID" && !value.is_null() && !value.is_object() && !value.is_array() {
            let s = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            if !is_guid(&s) {
                if allowed_columns.iter().any(|c| c == "ResCode") {
                    let col_q = quote_ident(dialect, "ResCode")?;
                    let ph = push_param(dialect, params, SqlParam::Text(s));
                    clauses.push(format!("{col_q} = {ph}"));
                    applied += 1;
                    continue;
                }
                if allowed_columns.iter().any(|c| c == "Code") {
                    let col_q = quote_ident(dialect, "Code")?;
                    let ph = push_param(dialect, params, SqlParam::Text(s));
                    clauses.push(format!("{col_q} = {ph}"));
                    applied += 1;
                    continue;
                }
            }
        }

        let col_q = quote_ident(dialect, key)?;

        // Special BirthDay handling
        if key.to_lowercase().contains("birthday") {
            let (mmdd, ends_with) = resolve_birthday_mmdd(value);
            if let Some(n) = mmdd {
                let ph = push_param(dialect, params, SqlParam::Int(n));
                clauses.push(format!("{col_q} IS NOT NULL AND CAST({col_q} AS INT) % 10000 = {ph}"));
                applied += 1;
                continue;
            }
            if let Some(ew) = ends_with {
                let len_ph = push_param(dialect, params, SqlParam::Int(ew.len() as i64));
                let val_ph = push_param(dialect, params, SqlParam::Text(ew));
                let expr = match dialect {
                    SqlDialect::SqlServer => {
                        format!("{col_q} IS NOT NULL AND RIGHT(CAST({col_q} AS VARCHAR(64)), {len_ph}) = {val_ph}")
                    }
                    SqlDialect::Postgres => {
                        format!("{col_q} IS NOT NULL AND RIGHT(CAST({col_q} AS TEXT), {len_ph}::int) = {val_ph}")
                    }
                };
                clauses.push(expr);
                applied += 1;
                continue;
            }
        }

        // Null
        if value.is_null() {
            clauses.push(format!("{col_q} IS NULL"));
            applied += 1;
            continue;
        }

        // Array -> IN (...)
        if let Some(arr) = value.as_array() {
            if !arr.is_empty() {
                let mut phs = Vec::with_capacity(arr.len());
                for item in arr {
                    let converted = convert_date_value(key, item);
                    phs.push(push_param(dialect, params, json_to_sql_param(&converted)));
                }
                clauses.push(format!("{col_q} IN ({})", phs.join(", ")));
                applied += 1;
            }
            continue;
        }

        // Object operators
        if let Some(obj) = value.as_object() {
            if let (Some(y_val), Some(m_val)) = (
                obj.get("year").or_else(|| obj.get("Year")),
                obj.get("month").or_else(|| obj.get("Month")),
            ) {
                if let (Some(year), Some(month)) = (y_val.as_i64(), m_val.as_i64()) {
                    if (1..=12).contains(&month) {
                        let last_day = days_in_month(year as i32, month as u32);
                        if let (Some(s), Some(e)) = (
                            format_ymd_int(year as i32, month as u32, 1),
                            format_ymd_int(year as i32, month as u32, last_day),
                        ) {
                            let p1 = push_param(dialect, params, SqlParam::Int(s));
                            let p2 = push_param(dialect, params, SqlParam::Int(e));
                            clauses.push(format!("{col_q} BETWEEN {p1} AND {p2}"));
                            applied += 1;
                            continue;
                        }
                    }
                }
            }

            if let Some(between) = obj
                .get("between")
                .or_else(|| obj.get("$between"))
                .or_else(|| obj.get("Between"))
                .and_then(Value::as_array)
            {
                if between.len() >= 2 {
                    let v1 = convert_date_value(key, &between[0]);
                    let v2 = convert_date_value(key, &between[1]);
                    let p1 = push_param(dialect, params, json_to_sql_param(&v1));
                    let p2 = push_param(dialect, params, json_to_sql_param(&v2));
                    clauses.push(format!("{col_q} BETWEEN {p1} AND {p2}"));
                    applied += 1;
                    continue;
                }
            }

            if let Some(in_arr) = obj
                .get("in")
                .or_else(|| obj.get("$in"))
                .or_else(|| obj.get("In"))
                .and_then(Value::as_array)
            {
                if !in_arr.is_empty() {
                    let mut phs = Vec::with_capacity(in_arr.len());
                    for item in in_arr {
                        let c = convert_date_value(key, item);
                        phs.push(push_param(dialect, params, json_to_sql_param(&c)));
                    }
                    clauses.push(format!("{col_q} IN ({})", phs.join(", ")));
                    applied += 1;
                    continue;
                }
            }

            if let Some(not_in_arr) = obj
                .get("notIn")
                .or_else(|| obj.get("not_in"))
                .or_else(|| obj.get("$nin"))
                .or_else(|| obj.get("NotIn"))
                .and_then(Value::as_array)
            {
                if !not_in_arr.is_empty() {
                    let mut phs = Vec::with_capacity(not_in_arr.len());
                    for item in not_in_arr {
                        let c = convert_date_value(key, item);
                        phs.push(push_param(dialect, params, json_to_sql_param(&c)));
                    }
                    clauses.push(format!("{col_q} NOT IN ({})", phs.join(", ")));
                    applied += 1;
                    continue;
                }
            }

            if let Some(like_s) = obj
                .get("like")
                .or_else(|| obj.get("$like"))
                .or_else(|| obj.get("contains"))
                .or_else(|| obj.get("search"))
                .and_then(Value::as_str)
            {
                let pattern = if like_s.contains('%') {
                    like_s.to_string()
                } else {
                    format!("%{like_s}%")
                };
                let ph = push_param(dialect, params, SqlParam::Text(pattern));
                clauses.push(format!("{col_q} LIKE {ph}"));
                applied += 1;
                continue;
            }

            if let Some(sw) = obj
                .get("startsWith")
                .or_else(|| obj.get("starts_with"))
                .and_then(Value::as_str)
            {
                let ph = push_param(dialect, params, SqlParam::Text(format!("{sw}%")));
                clauses.push(format!("{col_q} LIKE {ph}"));
                applied += 1;
                continue;
            }

            if let Some(ew) = obj
                .get("endsWith")
                .or_else(|| obj.get("ends_with"))
                .and_then(Value::as_str)
            {
                let ph = push_param(dialect, params, SqlParam::Text(format!("%{ew}")));
                clauses.push(format!("{col_q} LIKE {ph}"));
                applied += 1;
                continue;
            }

            let op_mappings: &[(&[&str], &str)] = &[
                (&["gte", ">=", "$gte", "from", "min", "start"], ">="),
                (&["gt", ">", "$gt"], ">"),
                (&["lte", "<=", "$lte", "to", "max", "end"], "<="),
                (&["lt", "<", "$lt"], "<"),
                (&["eq", "=", "==", "$eq"], "="),
                (&["neq", "!=", "<>", "$ne", "$neq"], "<>"),
            ];
            let mut handled = false;
            for (keys, sql_op) in op_mappings {
                for alias in *keys {
                    if let Some(v) = obj.get(*alias) {
                        if !v.is_null() {
                            let converted = convert_date_value(key, v);
                            let ph = push_param(dialect, params, json_to_sql_param(&converted));
                            clauses.push(format!("{col_q} {sql_op} {ph}"));
                            handled = true;
                            break;
                        }
                    }
                }
            }
            if handled {
                applied += 1;
                continue;
            }
        }

        // String primitive
        if let Some(s) = value.as_str() {
            let trimmed = s.trim();
            if is_date_column(key) {
                if let Some((start, end)) = parse_month_year(trimmed) {
                    let p1 = push_param(dialect, params, SqlParam::Int(start));
                    let p2 = push_param(dialect, params, SqlParam::Int(end));
                    clauses.push(format!("{col_q} BETWEEN {p1} AND {p2}"));
                    applied += 1;
                    continue;
                }
                if let Some((lhs, rhs)) = trimmed
                    .split_once("..")
                    .or_else(|| trimmed.split_once(" to "))
                {
                    let v1 = convert_date_value(key, &Value::String(lhs.trim().into()));
                    let v2 = convert_date_value(key, &Value::String(rhs.trim().into()));
                    let p1 = push_param(dialect, params, json_to_sql_param(&v1));
                    let p2 = push_param(dialect, params, json_to_sql_param(&v2));
                    clauses.push(format!("{col_q} BETWEEN {p1} AND {p2}"));
                    applied += 1;
                    continue;
                }
                let converted = convert_date_value(key, value);
                if converted.is_number() {
                    let ph = push_param(dialect, params, json_to_sql_param(&converted));
                    clauses.push(format!("{col_q} = {ph}"));
                    applied += 1;
                    continue;
                }
            }
            if trimmed.contains('%') {
                let ph = push_param(dialect, params, SqlParam::Text(trimmed.to_string()));
                clauses.push(format!("{col_q} LIKE {ph}"));
                applied += 1;
                continue;
            }
            let ph = push_param(dialect, params, SqlParam::Text(trimmed.to_string()));
            clauses.push(format!("{col_q} = {ph}"));
            applied += 1;
            continue;
        }

        // Numeric / Boolean primitive
        let ph = push_param(dialect, params, json_to_sql_param(value));
        clauses.push(format!("{col_q} = {ph}"));
        applied += 1;
    }

    if clauses.is_empty() {
        Ok((String::new(), 0))
    } else {
        Ok((format!(" WHERE {}", clauses.join(" AND ")), applied))
    }
}

/// Extract `table` from `params["table"]` or from a `FROM <table>` clause in `params["query"]`.
pub fn extract_table_name(params: &Value) -> Option<String> {
    if let Some(t) = params["table"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(t.to_string());
    }
    let query = params["query"].as_str()?;
    let tokens: Vec<&str> = query.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if pair[0].eq_ignore_ascii_case("FROM") {
            let cleaned = pair[1]
                .trim_matches(|c: char| c == '[' || c == ']' || c == '"' || c == '`' || c == ';' || c == ',')
                .split('.')
                .next_back()
                .unwrap_or("")
                .trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

pub fn build_select_query(
    dialect: SqlDialect,
    table: &str,
    columns: &[String],
    where_val: Option<&Value>,
    limit: Option<u64>,
) -> Result<BuiltQuery, String> {
    let table_q = quote_ident(dialect, table)?;
    let cols_q: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(dialect, c))
        .collect::<Result<Vec<_>, _>>()?;
    let mut params = Vec::new();
    let (where_sql, where_count) = build_where_clause(dialect, where_val, columns, &mut params)?;
    let clamped_limit = limit.unwrap_or(1000).clamp(1, 2000);

    let order_sql = if table == "tbl_Reservations" && columns.iter().any(|c| c == "FromDate") {
        format!(" ORDER BY {} DESC", quote_ident(dialect, "FromDate")?)
    } else if (table == "tbl_LogRes" || table == "tbl_Log")
        && columns.iter().any(|c| c == "LogDate")
    {
        format!(" ORDER BY {} DESC", quote_ident(dialect, "LogDate")?)
    } else {
        String::new()
    };

    let sql = match dialect {
        SqlDialect::SqlServer => format!(
            "SELECT TOP {clamped_limit} {} FROM {table_q}{where_sql}{order_sql}",
            cols_q.join(", ")
        ),
        SqlDialect::Postgres => format!(
            "SELECT {} FROM {table_q}{where_sql}{order_sql} LIMIT {clamped_limit}",
            cols_q.join(", ")
        ),
    };
    Ok(BuiltQuery {
        sql,
        params,
        where_count,
    })
}

pub fn build_count_query(
    dialect: SqlDialect,
    table: &str,
    allowed_columns: &[String],
    where_val: Option<&Value>,
) -> Result<BuiltQuery, String> {
    let table_q = quote_ident(dialect, table)?;
    let mut params = Vec::new();
    let (where_sql, where_count) =
        build_where_clause(dialect, where_val, allowed_columns, &mut params)?;
    let sql = format!("SELECT COUNT(*) AS total FROM {table_q}{where_sql}");
    Ok(BuiltQuery {
        sql,
        params,
        where_count,
    })
}

pub fn build_insert_query(
    dialect: SqlDialect,
    table: &str,
    allowed_columns: &[String],
    data: &Map<String, Value>,
) -> Result<BuiltQuery, String> {
    let filtered = filter_to_allowed_columns(data, allowed_columns);
    if filtered.is_empty() {
        return Err("Không có cột hợp lệ nào để insert.".into());
    }
    let table_q = quote_ident(dialect, table)?;
    let mut col_names = Vec::with_capacity(filtered.len());
    let mut phs = Vec::with_capacity(filtered.len());
    let mut params = Vec::with_capacity(filtered.len());

    for (col, val) in filtered {
        col_names.push(quote_ident(dialect, &col)?);
        let converted = convert_date_value(&col, &val);
        phs.push(push_param(dialect, &mut params, json_to_sql_param(&converted)));
    }

    let sql = format!(
        "INSERT INTO {table_q} ({}) VALUES ({})",
        col_names.join(", "),
        phs.join(", ")
    );
    Ok(BuiltQuery {
        sql,
        params,
        where_count: 0,
    })
}

pub fn build_update_query(
    dialect: SqlDialect,
    table: &str,
    allowed_columns: &[String],
    data: &Map<String, Value>,
    where_val: Option<&Value>,
) -> Result<BuiltQuery, String> {
    let filtered = filter_to_allowed_columns(data, allowed_columns);
    if filtered.is_empty() {
        return Err("Không có cột hợp lệ nào để update.".into());
    }
    let table_q = quote_ident(dialect, table)?;
    let mut params = Vec::new();
    let mut assignments = Vec::with_capacity(filtered.len());
    for (col, val) in filtered {
        let col_q = quote_ident(dialect, &col)?;
        let converted = convert_date_value(&col, &val);
        let ph = push_param(dialect, &mut params, json_to_sql_param(&converted));
        assignments.push(format!("{col_q} = {ph}"));
    }

    let (where_sql, where_count) =
        build_where_clause(dialect, where_val, allowed_columns, &mut params)?;
    if where_count == 0 {
        return Err("UPDATE bắt buộc phải có điều kiện WHERE — chặn update toàn bảng.".into());
    }

    let sql = format!("UPDATE {table_q} SET {}{where_sql}", assignments.join(", "));
    Ok(BuiltQuery {
        sql,
        params,
        where_count,
    })
}

pub fn build_delete_query(
    dialect: SqlDialect,
    table: &str,
    allowed_columns: &[String],
    where_val: Option<&Value>,
) -> Result<BuiltQuery, String> {
    let table_q = quote_ident(dialect, table)?;
    let mut params = Vec::new();
    let (where_sql, where_count) =
        build_where_clause(dialect, where_val, allowed_columns, &mut params)?;
    if where_count == 0 {
        return Err("DELETE bắt buộc phải có điều kiện WHERE — chặn xoá toàn bảng.".into());
    }
    let sql = format!("DELETE FROM {table_q}{where_sql}");
    Ok(BuiltQuery {
        sql,
        params,
        where_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn date_normalization_handles_iso_vn_month_year_and_today() {
        assert_eq!(convert_date_value("FromDate", &json!("2026-09-01")), json!(20260901));
        assert_eq!(convert_date_value("ArrivalDate", &json!("05/12/2026")), json!(20261205));
        assert_eq!(convert_date_value("GuestName", &json!("2026-09-01")), json!("2026-09-01"));
        assert_eq!(parse_month_year("2026-02"), Some((20260201, 20260228)));
        assert_eq!(parse_month_year("09/2026"), Some((20260901, 20260930)));
        let today = convert_date_value("DepartureDate", &json!("today"));
        assert!(today.as_i64().unwrap_or(0) > 20240101);
    }

    #[test]
    fn select_query_builds_parameterized_sqlserver_and_postgres_with_smart_where() {
        let cols = vec![
            "ID".into(),
            "ResCode".into(),
            "FromDate".into(),
            "Status".into(),
            "GuestName".into(),
        ];
        let where_val = json!({
            "FromDate": { "gte": "2026-12-01" },
            "Status": [1, 3],
            "ID": "51106",
            "IgnoredBadCol; DROP TABLE x": "evil"
        });

        let mssql = build_select_query(SqlDialect::SqlServer, "tbl_Reservations", &cols, Some(&where_val), Some(500)).unwrap();
        assert!(mssql.sql.starts_with("SELECT TOP 500 [ID], [ResCode]"));
        assert!(mssql.sql.contains("[FromDate] >= @P1"));
        assert!(mssql.sql.contains("[ResCode] = @P2"));
        assert!(mssql.sql.contains("[Status] IN (@P3, @P4)"));
        assert!(!mssql.sql.contains("IgnoredBadCol"));
        assert!(mssql.sql.ends_with("ORDER BY [FromDate] DESC"));
        assert_eq!(mssql.params.len(), 4);

        let pg = build_select_query(SqlDialect::Postgres, "tbl_Reservations", &cols, Some(&where_val), Some(500)).unwrap();
        assert!(pg.sql.contains("\"FromDate\" >= $1"));
        assert!(pg.sql.contains("LIMIT 500"));
    }

    #[test]
    fn query_builder_rejects_sql_injection_identifiers_and_empty_where_on_update_delete() {
        assert!(quote_ident(SqlDialect::SqlServer, "tbl_Rooms; DROP TABLE users").is_err());
        let cols = vec!["ID".into(), "Note".into()];
        let mut data = Map::new();
        data.insert("Note".into(), json!("ok"));

        let upd = build_update_query(SqlDialect::SqlServer, "tbl_Reservations", &cols, &data, None);
        assert!(upd.is_err());
        let del = build_delete_query(SqlDialect::Postgres, "tbl_Reservations", &cols, Some(&json!({})));
        assert!(del.is_err());
    }

    #[test]
    fn extract_table_name_reads_table_or_from_clause() {
        assert_eq!(
            extract_table_name(&json!({ "table": "tbl_Guests" })).as_deref(),
            Some("tbl_Guests")
        );
        assert_eq!(
            extract_table_name(&json!({ "query": "SELECT * FROM dbo.students WHERE id = 1;" })).as_deref(),
            Some("students")
        );
    }
}
