use serde_json::{Map, Value};

/// Explicit table permission & column whitelist entry for external datasources.
#[derive(Debug, Clone)]
pub struct TableSchemaRule {
    pub allowed_operations: Vec<String>,
    pub columns: Vec<String>,
    pub primary_key: String,
}

fn rule(ops: &[&str], cols: &[&str], pk: &str) -> TableSchemaRule {
    TableSchemaRule {
        allowed_operations: ops.iter().map(|s| (*s).to_string()).collect(),
        columns: cols.iter().map(|s| (*s).to_string()).collect(),
        primary_key: pk.to_string(),
    }
}

/// Look up a table in the 20-entry `hotelSunrightWhitelist`.
pub fn lookup_hotel_whitelist(table: &str) -> Option<TableSchemaRule> {
    match table {
        "tbl_Rooms" => Some(rule(
            &["select"],
            &[
                "ID", "RoomNo", "RoomTypeID", "RoomDescriptionID", "Floor",
                "NotInPlan", "POSType", "Cost", "RoomAddress", "GuestStatus",
                "RoS", "StartTime", "EndTime",
            ],
            "ID",
        )),
        "tbl_RoomTypes" => Some(rule(
            &["select"],
            &["ID", "Code", "Name", "RateHeaderID", "Orders", "OTACode"],
            "ID",
        )),
        "tbl_RoomStatus" => Some(rule(
            &["select"],
            &["ID", "Code", "Name", "Locktable", "FO", "PassNightAudit"],
            "ID",
        )),
        "tbl_Reservations" => Some(rule(
            &["select", "insert", "update"],
            &[
                "ID", "ResCode", "GuestID", "GuestTypeID", "GroupID", "RoomID", "RoomNo",
                "Status", "FromDate", "ToDate", "ArrivalDate", "DepartureDate",
                "ArrivalTime", "DepartureTime", "CheckInDate", "CheckInTime",
                "Nights", "NoAdults", "NoChildren", "NightRate", "TotalRate",
                "DepositPaid", "TotalDue", "Note", "DateCreate", "Breakfast",
                "EarlyCheckIn", "IsCancel", "IsDelete", "CompanyID", "Discount",
                "RateTypeID", "ExtraBedQty", "ExtraBedPrice", "Extras", "CancellationNote",
            ],
            "ID",
        )),
        "tbl_GuestBooking" => Some(rule(
            &["select", "insert", "update"],
            &[
                "ID", "ResCode", "BookingCode", "GuestName", "ArrivalDate", "DepartureDate",
                "Nights", "Adults", "Children", "TotalRooms", "Status", "BookingStatus",
                "SpecialNote", "PaymentMethode", "Note", "CancellationNote", "RoomTypeID",
                "NightRate", "GuestID", "FirstName", "DateCreate",
            ],
            "ID",
        )),
        "tbl_Guests" => Some(rule(
            &["select", "insert", "update"],
            &[
                "ID", "Code", "FirstName", "LastName", "Gender", "IdentifyNo",
                "Address", "Phone", "Fax", "Mail", "CompanyID", "NationalityID",
                "CountryID", "BirthDay", "ExactBirthDay", "Job", "Note",
                "PersonType", "BlackList",
            ],
            "ID",
        )),
        "tbl_DepositPayment" => Some(rule(
            &["select", "insert", "update"],
            &[
                "ID", "ItemID", "ResID", "DepositNumber", "Amount", "Paid",
                "CurrencyID", "ExchangeRate", "DepositDate", "DepositTime", "StaffID",
                "CustomerName", "Address", "Note", "PaymentID", "LinkInvoiceID",
                "TranToID", "Accounting",
            ],
            "ID",
        )),
        "tbl_HoaDonBanHang" => Some(rule(
            &["select"],
            &[
                "ID", "OrderNo", "DateCreate", "TimeCreate", "NhanVienPV", "ResID",
                "KhachHang", "SoKhach", "TongTien", "GiamGia", "Conlai", "ThanhToan",
                "DIEMBANHANG", "GhiChu", "TrangThai", "LoaiHD", "PaymentDate",
            ],
            "ID",
        )),
        "tbl_PaymentDetail" => Some(rule(
            &["select"],
            &[
                "ID", "PaymentNo", "InvoiceID", "InvoiceType", "DatePayment",
                "TimePayment", "Amount", "CurrencyID", "ResID", "OutLet", "GuestID",
            ],
            "ID",
        )),
        "tbl_Staff" => Some(rule(
            &["select"],
            &[
                "ID", "StaffCode", "FirstName", "LastName", "PositionID",
                "DepartmentID", "Gender", "Email", "Phone", "Description",
            ],
            "ID",
        )),
        "tbl_Items" => Some(rule(
            &["select"],
            &["ID", "Code", "Name", "UnitID", "SourceCategoryID", "Pos", "Status"],
            "ID",
        )),
        "tbl_LogRes" => Some(rule(
            &["select"],
            &[
                "ID", "LogDate", "LogTime", "ClientPC", "UserID", "UserName",
                "ResID", "RoomNo", "GuestName", "GroupName", "CompanyName",
                "CompanyID", "LogText", "Note", "Status", "IsDelete",
            ],
            "ID",
        )),
        "tbl_Companies" => Some(rule(
            &["select"],
            &[
                "ID", "RefNo", "Code", "Name", "NameEN", "CountryID",
                "Address", "Phone", "Email", "TaxCode", "CompanyType",
            ],
            "ID",
        )),
        "tbl_LaundryInvoice" => Some(rule(
            &["select"],
            &[
                "ID", "InvoiceNumber", "DateCreate", "TimeCreate", "StaffID", "ResID",
                "SameDayService", "RegularService", "Service", "Total", "Paid",
                "BlankDue", "CurrencyID", "Note",
            ],
            "ID",
        )),
        "tbl_HoaDonDichVu" => Some(rule(
            &["select"],
            &[
                "ID", "SoPhieu", "NgayTao", "GioTao", "CompanyID", "NguoiMuaHang",
                "TKNo", "TongTien", "CurrencyID", "TyGia", "DienGiai",
            ],
            "ID",
        )),
        "tbl_LinkGuests" => Some(rule(
            &["select"],
            &[
                "ID", "GuestID", "ResID", "Status", "FromDate", "ToDate",
                "ArrivalDate", "DepartureDate", "Nights", "ArrivalTime",
                "DepartureTime", "PersonType", "Manager", "RoomMate",
            ],
            "ID",
        )),
        "tbl_Nationality" => Some(rule(
            &["select"],
            &["ID", "Code", "NameEN", "NameVN", "ContinentID"],
            "ID",
        )),
        "tbl_Groups" => Some(rule(
            &["select"],
            &[
                "ID", "GroupName", "GuestTypeID", "LanguageID", "ContactFirstName",
                "ContactLastName", "Address", "NationalityID", "CountryID",
                "Phone", "Email", "CompanyID",
            ],
            "ID",
        )),
        "rooms" => Some(rule(
            &["select"],
            &["ID", "RoomNo", "RoomTypeID", "Floor", "GuestStatus", "StartTime", "EndTime"],
            "ID",
        )),
        "bookings" => Some(rule(
            &["select", "insert", "update"],
            &[
                "ID", "ResCode", "GuestName", "ArrivalDate", "DepartureDate",
                "Nights", "TotalRooms", "Status", "Note",
            ],
            "ID",
        )),
        _ => None,
    }
}

/// Verify that `table` is in the hotel whitelist and `operation` is permitted on it.
pub fn assert_whitelisted(table: &str, operation: &str) -> Result<TableSchemaRule, String> {
    let entry = lookup_hotel_whitelist(table).ok_or_else(|| {
        format!("Bảng \"{table}\" không nằm trong whitelist — không được phép thao tác.")
    })?;
    let op_lower = operation.trim().to_lowercase();
    let is_allowed = entry.allowed_operations.iter().any(|o| o == &op_lower)
        || ((op_lower == "count" || op_lower == "aggregate")
            && entry.allowed_operations.iter().any(|o| o == "select"));
    if !is_allowed {
        return Err(format!(
            "Thao tác \"{operation}\" không được phép trên bảng \"{table}\"."
        ));
    }
    Ok(entry)
}

/// Retain only columns explicitly declared in `allowed`.
pub fn filter_to_allowed_columns(
    data: &Map<String, Value>,
    allowed: &[String],
) -> Vec<(String, Value)> {
    data.iter()
        .filter(|(k, _)| allowed.iter().any(|a| a == *k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_contains_all_20_entries_and_blocks_unknown_table() {
        let all_names = [
            "tbl_Rooms", "tbl_RoomTypes", "tbl_RoomStatus", "tbl_Reservations",
            "tbl_GuestBooking", "tbl_Guests", "tbl_DepositPayment", "tbl_HoaDonBanHang",
            "tbl_PaymentDetail", "tbl_Staff", "tbl_Items", "tbl_LogRes",
            "tbl_Companies", "tbl_LaundryInvoice", "tbl_HoaDonDichVu", "tbl_LinkGuests",
            "tbl_Nationality", "tbl_Groups", "rooms", "bookings",
        ];
        assert_eq!(all_names.len(), 20);
        for name in all_names {
            assert!(lookup_hotel_whitelist(name).is_some(), "Missing whitelist entry: {name}");
        }
        assert!(assert_whitelisted("sys_users", "select").is_err());
    }

    #[test]
    fn whitelist_blocks_write_on_readonly_table_and_allows_count_on_select() {
        assert!(assert_whitelisted("tbl_Rooms", "insert").is_err());
        assert!(assert_whitelisted("tbl_Rooms", "update").is_err());
        assert!(assert_whitelisted("tbl_Rooms", "delete").is_err());
        assert!(assert_whitelisted("tbl_Rooms", "count").is_ok());
        assert!(assert_whitelisted("tbl_Rooms", "aggregate").is_ok());
        assert!(assert_whitelisted("tbl_Reservations", "update").is_ok());
    }
}
