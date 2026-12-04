# Schema & Migration Parity Report (Node.js vs Rust `opc-db`)

- **Ngày đối chiếu:** 2026-12-04
- **Phạm vi nguồn Node.js:**
  - `services/api/migrations/postgresql/001_init.sql` + `002_add_tool_execution_fields.sql`
  - `services/api/migrations/sqlite/001_init.sql` + `002_add_tool_execution_fields.sql`
  - `services/api/src/db/prisma/schema.prisma`
  - `services/api/src/db/prisma/schema.sqlite.prisma`
  - `services/api/src/db/prisma/migrations/` (`20260913131433_init`, `20260913141904_add_founder`, `20260914133007_add_tool_execution_fields`)
  - `services/api/src/db/selfHealDb.ts`
- **Phạm vi đích Rust (`crates/opc-db`):**
  - `crates/opc-db/migrations/postgresql/001_init.sql`
  - `crates/opc-db/migrations/sqlite/001_init.sql`
- **Ghi chú chính thức về SQL Server:** Đã chốt **bỏ SQL Server làm database nội bộ cho `opc-db`**, nên `services/api/migrations/sqlserver/` và `services/api/src/db/prisma/schema.sqlserver.prisma` không nằm trong phạm vi đối chiếu parity.

---

## Kết luận tổng quan

- **11/11 bảng đã đầy đủ trong `crates/opc-db/migrations/{postgresql,sqlite}/001_init.sql`** (`departments`, `agents`, `tools`, `agent_tool_permissions`, `tasks`, `decision_packages`, `audit_logs`, `founders`, `knowledge_chunks`, `company_settings`, `system_lookups`).
- **Không thiếu cột, bảng, hay index/unique constraint nào ở phía Rust** so với tổng hợp từ Node (`001+002` + `schema.prisma` + `schema.sqlite.prisma` + `selfHealDb.ts`), bao gồm cả 2 cột từ `002_add_tool_execution_fields.sql` (`decision_packages.tool_id`, `decision_packages.params_json`).
- **Không cần tạo `002_parity_sync.sql`** cho PostgreSQL hoặc SQLite.
- **Mở rộng có chủ đích ở Rust:** Bảng `founders` trong Rust có thêm cột `role` (`DEFAULT 'founder'`), và kiểu timestamp ở PostgreSQL dùng `TEXT` (RFC3339 string) thay vì `TIMESTAMP` để đồng nhất row mapper `String` giữa SQLite và PostgreSQL (xem mục Khác biệt kiểu dữ liệu bên dưới).

---

## Bảng đối chiếu tổng hợp 11 bảng (PostgreSQL & SQLite)

| # | Bảng | Node `001+002` | Node Prisma (`schema.prisma` / `schema.sqlite.prisma` + migrations) | Rust PG (`001_init.sql`) | Rust SQLite (`001_init.sql`) | Trạng thái |
|---|---|---|---|---|---|---|
| 1 | `departments` | 3 cột | 3 cột | 3 cột | 3 cột | Khớp 100% |
| 2 | `agents` | 10 cột (cũ) | 13 cột (`+budget_cap_usd, suspended_reason, active`) | 13 cột | 13 cột | Khớp đủ 13 cột Prisma |
| 3 | `tools` | 5 cột | 5 cột | 5 cột | 5 cột | Khớp 100% |
| 4 | `agent_tool_permissions` | 3 cột + PK | 3 cột + PK | 3 cột + PK (`NOT NULL`) | 3 cột + PK (`NOT NULL`) | Khớp 100% |
| 5 | `tasks` | 10 cột (cũ) | 14 cột (`+review_needed_by_role, internal_review_notes, result, updated_at`) | 14 cột | 14 cột | Khớp đủ 14 cột Prisma |
| 6 | `decision_packages` | 14 cột (`001` + `tool_id`, `params_json` từ `002`) | 15 cột (`+created_at`) | 15 cột | 15 cột | Khớp đủ 15 cột Prisma + `002` |
| 7 | `audit_logs` | 9 cột (`SERIAL` / `INTEGER AUTOINCREMENT`) | 9 cột | 9 cột (`BIGSERIAL`) | 9 cột (`INTEGER AUTOINCREMENT`) | Khớp đủ 9 cột |
| 8 | `founders` | Chưa có | 6 cột + `UNIQUE(email)` (có ở `schema.sqlite.prisma` & migration `add_founder`; thiếu model trong `schema.prisma`) | 7 cột (`+role`) + `UNIQUE(email)` | 7 cột (`+role`) + `UNIQUE(email)` | Khớp đủ 6 cột Node + mở rộng `role` |
| 9 | `knowledge_chunks` | Chưa có | 7 cột | 7 cột | 7 cột | Khớp 100% |
| 10 | `company_settings` | Chưa có | 12 cột (`id='singleton'`, gồm `embedding_api_key`, `temperature`) | 12 cột | 12 cột | Khớp 100% |
| 11 | `system_lookups` | Chưa có | 8 cột + `UNIQUE(category, raw_code)` (+ `selfHealDb.ts`) | 8 cột + `UNIQUE(category, raw_code)` | 8 cột + `UNIQUE(category, raw_code)` | Khớp 100% |

---

## Đối chiếu chi tiết từng bảng

### 1. `departments`
- **Cột chung (Node & Rust):** `id` (PK), `name` (`NOT NULL`), `manager_agent_id` (nullable).
- **PostgreSQL:** `VARCHAR(50)` / `VARCHAR(100)` khớp giữa Node `001_init.sql` và Rust `001_init.sql`.
- **SQLite:** Node `001_init.sql` dùng `VARCHAR(...)`, Rust dùng `TEXT` (tương đương trên SQLite).

### 2. `agents`
- **Cột đầy đủ (13 cột theo Prisma & Rust):**
  - `id` (PK), `name` (`NOT NULL`), `title` (`NOT NULL`), `department_id` (FK -> `departments(id)`), `reports_to`, `mission` (`NOT NULL`), `status` (`NOT NULL DEFAULT 'READY'`), `autonomy_level` (`INTEGER NOT NULL DEFAULT 1`), `budget_cap_usd` (nullable float), `suspended_reason` (nullable text), `monthly_cost_usd` (`NOT NULL DEFAULT 0`), `active` (`BOOLEAN NOT NULL DEFAULT TRUE` ở PG / `INTEGER NOT NULL DEFAULT 1` ở SQLite), `created_at` (`DEFAULT CURRENT_TIMESTAMP`).
- **Lưu ý Node `001_init.sql`:** File SQL tham chiếu cũ chỉ có 10 cột (thiếu `budget_cap_usd`, `suspended_reason`, `active`), trong khi `schema.prisma`, `schema.sqlite.prisma` và Rust `001_init.sql` đều có đủ 13 cột.

### 3. `tools`
- **Cột đầy đủ (5 cột):** `id` (PK), `name` (`NOT NULL`), `description` (nullable), `risk_level` (`NOT NULL DEFAULT 'R1'`), `requires_approval` (`BOOLEAN NOT NULL DEFAULT FALSE` ở PG / `INTEGER NOT NULL DEFAULT 0` ở SQLite).
- **Trạng thái:** Khớp hoàn toàn giữa Node và Rust (PG & SQLite).

### 4. `agent_tool_permissions`
- **Cột & ràng buộc:** `agent_id` (FK -> `agents(id)`), `tool_id` (FK -> `tools(id)`), `permission_level` (`NOT NULL`), `PRIMARY KEY (agent_id, tool_id)`.
- **Trạng thái:** Khớp hoàn toàn. Rust khai báo tường minh `NOT NULL` cho `agent_id` và `tool_id` giống Prisma migration.

### 5. `tasks`
- **Cột đầy đủ (14 cột theo Prisma & Rust):**
  - `id` (PK), `parent_task_id`, `title` (`NOT NULL`), `objective` (`NOT NULL`), `assigned_to` (FK -> `agents(id)`), `status` (`NOT NULL DEFAULT 'NEW'`), `risk_level` (`NOT NULL DEFAULT 'R1'`), `review_needed_by_role` (`NOT NULL DEFAULT 'none'`), `internal_review_notes`, `result`, `created_by` (`NOT NULL DEFAULT 'FOUNDER'`), `created_at` (`DEFAULT CURRENT_TIMESTAMP`), `updated_at` (`DEFAULT CURRENT_TIMESTAMP`), `completed_at`.
- **Lưu ý Node `001_init.sql`:** File SQL tham chiếu cũ chỉ có 10 cột (thiếu `review_needed_by_role`, `internal_review_notes`, `result`, `updated_at`); Rust `001_init.sql` đã có đủ 14 cột khớp `schema.prisma` và `schema.sqlite.prisma`.

### 6. `decision_packages`
- **Cột đầy đủ (15 cột theo Prisma + `002_add_tool_execution_fields.sql` & Rust):**
  - `id` (PK), `task_id` (FK -> `tasks(id)`), `agent_id` (FK -> `agents(id)`), `decision_title` (`NOT NULL`), `reason` (`NOT NULL`), `evidence`, `risk_level` (`NOT NULL`), `ai_recommendation`, `confidence_score`, `options_json`, `tool_id` (từ `002`), `params_json` (từ `002`), `status` (`NOT NULL DEFAULT 'PENDING'`), `created_at` (`DEFAULT CURRENT_TIMESTAMP`), `decided_at`.
- **Trạng thái:** Cả `tool_id` và `params_json` từ `002_add_tool_execution_fields.sql`, cùng `created_at` từ Prisma, đều đã có sẵn trong `crates/opc-db/migrations/{postgresql,sqlite}/001_init.sql`.

### 7. `audit_logs`
- **Cột đầy đủ (9 cột):** `id` (auto-increment PK), `agent_id`, `task_id`, `tool_id`, `action` (`NOT NULL`), `input_payload`, `result_summary`, `risk_level`, `timestamp` (`DEFAULT CURRENT_TIMESTAMP`).
- **Khác biệt nhỏ ở PG:** Node `001_init.sql` dùng `SERIAL`; Rust PG dùng `BIGSERIAL` (khớp `i64` trong `opc-types`).

### 8. `founders`
- **Node:** Chưa có trong `001_init.sql` và bị thiếu trong `schema.prisma`, nhưng có đầy đủ trong `schema.sqlite.prisma` và `prisma/migrations/20260913141904_add_founder/migration.sql` (6 cột: `id` default `'founder_1'`, `email` unique, `password_hash`, `totp_secret`, `totp_enabled` default `false`, `created_at`).
- **Rust (`001_init.sql` PG & SQLite):** Có đủ 6 cột của Node + `UNIQUE(email)` và bổ sung cột `role` (`VARCHAR(30)` / `TEXT` `NOT NULL DEFAULT 'founder'`).

### 9. `knowledge_chunks`
- **Cột đầy đủ (7 cột theo Prisma & Rust):** `id` (PK), `document_id` (`NOT NULL`), `title` (`NOT NULL`), `content` (`NOT NULL`), `embedding` (`NOT NULL`), `source`, `created_at` (`DEFAULT CURRENT_TIMESTAMP`).
- **Trạng thái:** Khớp 100%.

### 10. `company_settings`
- **Cột đầy đủ (12 cột theo Prisma, `selfHealDb.ts` & Rust):**
  - `id` (PK `DEFAULT 'singleton'`), `monthly_budget_cap_usd`, `llm_provider`, `gemini_api_key`, `openai_api_key`, `anthropic_api_key`, `custom_llm_url`, `custom_llm_api_key`, `orchestrator_model`, `embedding_api_key`, `temperature`, `updated_at`.
- **Trạng thái:** Khớp 100% (bao gồm `embedding_api_key` và `temperature` từ `selfHealDb.ts`).

### 11. `system_lookups`
- **Cột & ràng buộc (8 cột + 1 unique constraint theo Prisma, `selfHealDb.ts` & Rust):**
  - `id` (PK), `category` (`NOT NULL`), `raw_code` (`INTEGER NOT NULL`), `standard_key` (`NOT NULL`), `display_name` (`NOT NULL`), `description`, `is_active` (`NOT NULL DEFAULT TRUE/1`), `updated_at` (`DEFAULT CURRENT_TIMESTAMP`).
  - `UNIQUE(category, raw_code)` (khớp `@@unique([category, rawCode])` ở Prisma và `system_lookups_category_raw_code_key` ở `selfHealDb.ts`).
- **Trạng thái:** Khớp 100%.

---

## Khác biệt kiểu dữ liệu / hành vi cần lưu ý (non-breaking trên DB mới)

1. **Cột thời gian trên PostgreSQL (`TIMESTAMP` vs `TEXT`):**
   - Node (`001_init.sql` & `schema.prisma`) khai báo `created_at`, `updated_at`, `completed_at`, `decided_at`, `timestamp` là `TIMESTAMP` / `DateTime`.
   - Rust (`crates/opc-db/migrations/postgresql/001_init.sql`) khai báo các cột này là `TEXT` với `DEFAULT CURRENT_TIMESTAMP::TEXT` và ghi chuỗi RFC3339 (`Utc::now().to_rfc3339()`), tương ứng với struct row mapper `String` trong `crates/opc-db/src/postgres.rs`.
   - **Hệ quả:** Hoàn toàn đồng bộ khi chạy DB mới do Rust migrate, nhưng nếu trỏ `opc-api` vào một PostgreSQL DB cũ do Prisma tạo sẵn (cột kiểu `TIMESTAMP`), cần cân nhắc bước chuyển đổi kiểu hoặc cast ở tầng truy vấn trong pha tích hợp PostgreSQL.
2. **Kiểu số thực trên PostgreSQL (`DECIMAL` vs `DOUBLE PRECISION`):**
   - Node `001_init.sql` dùng `DECIMAL(10,2)` (`agents.monthly_cost_usd`) và `DECIMAL(5,2)` (`decision_packages.confidence_score`), trong khi Prisma `schema.prisma` dùng `Float` (`DOUBLE PRECISION`) và Rust `001_init.sql` dùng `DOUBLE PRECISION` (khớp `schema.prisma`).
3. **Auto-increment ID trên `audit_logs` (PostgreSQL):**
   - Node dùng `SERIAL`, Rust dùng `BIGSERIAL` (tương thích ngược và an toàn hơn cho dải `i64`).

---

## Kiểm chứng

- Chạy `cargo test --workspace`: **PASS** (41/41 tests passed: `opc-api/contract_test` 6 passed — thực thi `SqliteStore::migrate()` với `crates/opc-db/migrations/sqlite/001_init.sql`, `opc-core` 3 passed, `opc-integrations` 1 passed, `opc-llm` 2 passed, `opc-types` 29 passed).
