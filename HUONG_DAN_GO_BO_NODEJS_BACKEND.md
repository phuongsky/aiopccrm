# Hướng dẫn loại bỏ backend Node.js khỏi AI-OPC (giữ nguyên nghiệp vụ)

Repo: `phuongsky/ai_opc` — nhánh tham chiếu: `main` (đã merge PR #1 `feature/rust-backend`).
Ngôn ngữ: tài liệu tiếng Việt; lệnh, tên file, tên biến giữ nguyên tiếng Anh.

---

## 0. Đọc trước: phát hiện quan trọng

1. **Hai backend đang cùng tồn tại trên `main`**:
   - Node.js (cũ): `services/api` — ~24.000 dòng TS, 117 file.
   - Rust (mới): `crates/opc-api` (+ `opc-core`, `opc-db`, `opc-llm`, `opc-integrations`, `opc-types`) — ~8.500 dòng.
   - Nhánh `ai_opc_v1` và `ai_opc_v2` **chỉ có Node**; nhánh `main` và `feature/rust-backend` mới có Rust.
2. **Rust CHƯA ngang bằng Node.** Rust đã phủ gần hết route REST, nhưng nhiều tính năng nền và tích hợp chưa có (xem mục 2). **Xoá `services/api` ngay bây giờ sẽ làm mất tính năng.** Vì vậy hướng dẫn này chia 2 pha: *(A) lấp khoảng trống cho đến khi ngang bằng* rồi mới *(B) chuyển môi trường chạy và xoá Node*.
3. Rust đang có cơ chế "strangler": route nào Rust chưa có sẽ được proxy sang Node qua biến `NODE_FALLBACK_URL` (`crates/opc-api/src/routes/mod.rs`). Khi xoá Node, cơ chế này phải gỡ theo, và **mọi route phải có sẵn ở Rust** — nếu không sẽ trả 404/502.
4. Phạm vi "code Node.js cần loại bỏ" = **backend `services/api`** và mọi thứ chỉ phục vụ nó. **Không xoá** `apps/web` (Next.js) và `apps/mobile`: đó là frontend, vẫn cần Node/pnpm để build.

---

## 1. Quy tắc cho AI Agent (tránh nhầm backend)

Đây là backend chính thức: **`crates/opc-api` (Rust)**. Từ nay:

| Việc | Lệnh ĐÚNG (Rust) | Lệnh SAI (Node, đã cũ) |
|---|---|---|
| Chạy API + WebSocket + Agent Worker | `cargo run -p opc-api` (hoặc `-- serve`) | `pnpm dev:api` |
| Migrate DB | `cargo run -p opc-api -- migrate` | `pnpm db:migrate`, `prisma migrate` |
| Seed dữ liệu mặc định | `cargo run -p opc-api -- seed` | `pnpm db:seed` |
| Tạo tài khoản Founder | `cargo run -p opc-api -- bootstrap-founder --email … --password …` | `pnpm bootstrap:founder` |
| Test | `cargo test --workspace` | `tsx src/scripts/test*.ts` |
| Kiểm tra sống | `GET http://localhost:8000/health` → phải có `"engine":"rust"` | — |

- Khi sửa/thêm tính năng backend: **chỉ sửa trong `crates/`**. Không sửa `services/api` (trừ khi đang làm đúng các bước ở Pha A để đọc logic cũ làm chuẩn).
- Logic nghiệp vụ gốc nằm ở `services/api/src/modules/*`; coi đó là **bản tham chiếu hành vi** để port, không phải nơi phát triển tiếp.
- Nếu `/health` không trả `"engine":"rust"` nghĩa là đang chạy nhầm Node.

---

## 2. Bảng đối chiếu hiện trạng (đã kiểm tra trên `main`)

### 2.1 Route REST — gần đủ
Rust đã có các nhóm: `/api/auth`, `/api/commands`, `/api/decisions`, `/api/agents`, `/api/departments`, `/api/tasks`, `/api/tools`, `/api/audit-logs`, `/api/knowledge`, `/api/onboarding`, `/api/settings`, `/api/notifications`, `/health`, `/ws`, static `/exports` và `/api/reports/download`.

**Thiếu so với Node:**
- `POST /api/auth/google` (đăng nhập Google; Rust còn trả `googleClientId: ""`, `googleConfigured: false`).
- Các route Zalo QR/webhook mà frontend `ZaloLoginModal.tsx` gọi dưới `/api/zalo/*` (Node đăng ký qua `initZaloQrBridge`; Rust mới chỉ có `status` và `check-session` dạng giả).

> Việc cần làm: tự động hoá so sánh (xem Bước A1) thay vì tin vào danh sách này.

### 2.2 Tính năng nền / tích hợp — CHƯA có ở Rust

| Tính năng (Node) | File Node | Trạng thái Rust |
|---|---|---|
| Agent Worker + Reasoner đầy đủ (suy luận, gọi tool, chuyển trạng thái, review nội bộ, ngân sách) | `agents/agentWorker.ts` (3.247 dòng), `agentReasoner.ts` (1.290) | `opc-core/worker.rs` chỉ 206 dòng — **khoảng cách lớn nhất** |
| Tool drivers thật: `tool_web_search`, `tool_send_email`, `tool_db_read/write`, `tool_crm_sync`, `tool_hotel_dbs_read/write/describe_schema`… | `agents/toolDrivers.ts` | Gateway có, nhưng tool không có driver chỉ trả "executed: true" giả (`governance.rs`, nhánh *fallback stub*) |
| Cron reset chi phí hằng tháng | `cost/monthlyCostResetCron.ts` | Chưa có (không có scheduler) |
| Periodic jobs (báo cáo định kỳ, nhắc việc) | `notifications/periodicJobs.ts`, `weeklyReport.ts` | Chưa có |
| Telegram nhận lệnh 2 chiều | `telegramInbound.ts` | Chỉ gửi đi (`send_telegram`), chưa nhận |
| Zalo Bot nhận lệnh | `zaloBotInbound.ts` | Chỉ gửi đi |
| Zalo cá nhân (zca-js): QR login, listener, gửi tin | `zalo.ts`, `zaloInbound.ts`, `zaloQrBridge.ts`, `zaloAuthService.ts` | Chỉ gọi `ZALO_SIDECAR_URL/send` (cầu nối Node tuỳ chọn, chưa tồn tại trong repo) |
| Email (nodemailer) | `notifications/email.ts` | Chưa có (không có `lettre`) |
| Báo cáo PDF / room-night / weekly | `reports/*` | Chỉ ghi file (`write_report_file`), chưa tạo PDF |
| Đọc file tải lên: PDF, DOCX, XLSX | `serverFileParser.ts` | Chưa có (không có crate parse) |
| DB ngoài SQL Server (khách sạn): kết nối, CRUD whitelist, introspection | `datasources/externalDbClient.ts`, `hotelSunrightCrud.ts` (1.052 dòng), `schemaIntrospection.ts` | `validate_external_db_config` chỉ kiểm tra cấu hình, **không kết nối thật**; không có `tiberius` |
| Đăng nhập Google | `googleAuthService.ts` | Chưa có |
| Ghi cấu hình kênh đăng nhập ra `.env` | `authChannelsConfig.ts` | Lưu trong state; cần xác nhận có ghi bền vững |
| Lookup, RBAC, cockpit-nav, accounts, settings | `lookupService`, `rbacService`, … | Có route; cần kiểm chứng tương đương hành vi |
| Migration `002_add_tool_execution_fields` (+ SQL Server) | `services/api/migrations/*` | `crates/opc-db/migrations` chỉ có `001_init.sql` cho PG/SQLite → **cần xác nhận các cột đã được gộp vào 001** |
| Self-heal DB khi khởi động | `db/selfHealDb.ts` | Không thấy tương đương |
| SQL Server làm DB nội bộ | `migrations/sqlserver`, `schema.sqlserver.prisma` | Rust chỉ hỗ trợ PostgreSQL + SQLite |

---

## PHA A — Đưa Rust lên ngang bằng Node (bắt buộc trước khi xoá)

### Bước A0 — Chuẩn bị nhánh và mốc an toàn
```bash
git checkout main && git pull
git tag pre-node-removal            # mốc quay lại
git checkout -b chore/rust-parity
```

### Bước A1 — Tự động hoá so sánh route (chống nhầm lẫn)
1. Xuất danh sách route Node: trích `router.(get|post|put|patch|delete)` trong `services/api/src/routes/*.ts` + prefix ở `index.ts` → `parity/node_routes.txt` (dạng `METHOD /path`).
2. Xuất danh sách route Rust từ `crates/opc-api/src/routes/*.rs` (`.route(...)`) → `parity/rust_routes.txt`. Lưu ý chuẩn hoá `/:id` (Node) ↔ `/{id}` (Rust).
3. `diff` hai file; mọi dòng chỉ có ở Node là việc phải port (hiện biết chắc: `POST /api/auth/google` và nhóm `/api/zalo/*`).
4. Đưa script này vào CI để route thiếu làm CI đỏ.

### Bước A2 — Bộ test hợp đồng chạy được trên cả hai backend
1. `crates/opc-api/tests/contract_test.rs` đã có (218 dòng) — mở rộng để phủ **tất cả** route ở A1.
2. Chuyển các kịch bản trong `services/api/src/scripts/test*.ts` (≈28 file: RBAC, notification, knowledge base, budget guardrail, agent lifecycle, arrivals/departures khách sạn…) thành test tích hợp Rust hoặc test HTTP chạy theo biến `BASE_URL`, để cùng một test chạy được với Node (`:8001`) và Rust (`:8000`).
3. Ghi lại phản hồi mẫu (golden JSON) từ Node cho từng route quan trọng, so với Rust (bỏ qua trường ngẫu nhiên: id, timestamp).

### Bước A3 — Lấp khoảng trống, theo thứ tự ưu tiên
Mỗi mục: đọc file Node tương ứng làm chuẩn hành vi → viết Rust → thêm test hợp đồng → tick vào bảng 2.2.

1. **Migration & schema**: đối chiếu `services/api/migrations/{postgresql,sqlite}/001+002` với `crates/opc-db/migrations/*`; bổ sung cột/bảng còn thiếu (đặc biệt trường thực thi tool). Quyết định chính thức có giữ SQL Server nội bộ hay không (khuyến nghị: bỏ, chỉ giữ PG + SQLite; SQL Server chỉ dùng cho DB khách sạn bên ngoài).
2. **Tool Gateway + tool drivers** (`opc-core/governance.rs`): thay *fallback stub* bằng driver thật cho từng `tool_*` ở bảng 2.2. Bất biến phải giữ: mọi tác vụ ra ngoài đi qua gateway; audit log chỉ ghi thêm, không sửa/xoá.
3. **Agent Worker/Reasoner** (`opc-core/worker.rs`): port đủ vòng đời task (nhận → kiểm quyền → gọi LLM → gọi tool → review nội bộ → hoàn tất/requeue), ngân sách agent, đếm chi phí, phát sự kiện WebSocket. Nên chia nhỏ theo hàm của `agentWorker.ts`, port từng phần và test.
4. **Datasource khách sạn**: thêm `tiberius` vào `opc-integrations`; port `externalDbClient`, whitelist `hotelSunright`, `hotelSunrightCrud`, `schemaIntrospection`; `POST /api/settings/datasource/test` phải kết nối thật.
5. **Scheduler**: thêm `tokio-cron-scheduler` (hoặc vòng `tokio::time::interval`) cho reset chi phí hằng tháng và periodic jobs; khởi động trong `main.rs` cùng với worker, huỷ êm bằng `CancellationToken`.
6. **Kênh thông báo 2 chiều**: Telegram polling nhận lệnh; Zalo Bot polling nhận lệnh; email bằng `lettre`.
7. **Báo cáo & file**: PDF (nhúng font Unicode tiếng Việt), room-night report, weekly report; parse PDF/DOCX/XLSX cho `/api/knowledge/parse-file`.
8. **Đăng nhập Google** (`POST /api/auth/google`) bằng `oauth2`/`openidconnect`, kèm `googleClientId`/`googleConfigured` đúng.
9. **Zalo cá nhân (zca-js)** — xem Bước A4.
10. **Self-heal / khởi động**: chạy `migrate` + `seed` + `bootstrap-founder` tự động khi `serve` (đã có một phần trong `main.rs`); bổ sung các kiểm tra tự phục hồi mà `selfHealDb.ts` đang làm, nếu còn cần.

### Bước A4 — Quyết định riêng cho Zalo (zca-js)
`zca-js` là thư viện Node không chính thức, **không có bản Rust**. Có hai lựa chọn:
- **(Khuyến nghị) Giữ một "Zalo bridge" Node nhỏ, tách khỏi backend**: thư mục riêng `services/zalo-bridge/` (chỉ vài file: QR login, listener, `/send`, webhook gọi ngược về Rust). Rust đã sẵn `ZALO_SIDECAR_URL`. Đây là phần Node *duy nhất* còn lại, không chứa nghiệp vụ, và chỉ bật khi dùng Zalo cá nhân.
- Tự cài lại giao thức Zalo bằng Rust: rủi ro cao, dễ hỏng khi Zalo đổi API — không khuyến nghị.

Nếu chọn "gỡ hoàn toàn Node", phải bỏ tính năng Zalo cá nhân (QR/listener) và chỉ giữ Zalo Bot Platform + Telegram. Cần chủ dự án quyết định rõ trước khi xoá.

### Bước A5 — Tiêu chí "ngang bằng" (cổng kiểm soát để sang Pha B)
Chỉ sang Pha B khi **tất cả** đúng:
- [ ] Diff route (A1) rỗng.
- [ ] Toàn bộ test hợp đồng (A2) xanh trên Rust.
- [ ] Mọi dòng bảng 2.2 đã được tick hoặc có quyết định bỏ có chữ ký (ví dụ: bỏ SQL Server nội bộ, bỏ Zalo cá nhân).
- [ ] Chạy song song Rust và Node trên cùng dữ liệu thử ≥ vài ngày, so sánh audit log, chi phí LLM, trạng thái task — không lệch.
- [ ] `NODE_FALLBACK_URL` để trống mà không còn request nào bị 404/502.

---

## PHA B — Chuyển môi trường chạy sang Rust rồi xoá Node

Làm từng commit nhỏ, mỗi commit chạy `cargo test --workspace` và smoke test (Bước B9).

### Bước B1 — Tắt đường fallback
- Đặt `NODE_FALLBACK_URL=` (rỗng) ở mọi môi trường; xác nhận không có lưu lượng nào còn đi vào Node (xem log Rust `Proxy error`).
- Xoá `strangler_fallback` trong `crates/opc-api/src/routes/mod.rs`, trường `node_fallback_url` trong `config.rs`, và `.fallback(...)` trong `lib.rs`; fallback mặc định là 404 JSON.

### Bước B2 — Docker
1. Tạo `crates/opc-api/Dockerfile` (multi-stage):
   - Stage build: `rust:1-slim`, dùng `cargo-chef` để cache; `cargo build --release -p opc-api`.
   - Stage chạy: `debian:bookworm-slim` (hoặc distroless), copy binary `opc-api`, chạy `opc-api serve`.
2. Sửa `docker-compose.yml`: dịch vụ `api` đổi `dockerfile: crates/opc-api/Dockerfile`; giữ `PORT`, `DB_PROVIDER`, `DATABASE_URL`, `JWT_SECRET`, `CORS_ORIGIN`; thêm các biến Rust cần (`FOUNDER_EMAIL`, `FOUNDER_PASSWORD`, `EXPORTS_DIR`…); thêm `volumes` cho thư mục `exports`.
3. `docker compose up -d --build` rồi kiểm tra `/health`.

### Bước B3 — Desktop (Tauri) bỏ sidecar Node
Hiện `apps/desktop/src-tauri/src/main.rs` spawn sidecar `api-server`, và `tauri.conf.json` đóng gói `binaries/api-server` + `query_engine-windows.dll.node` (của Prisma) + `data/company_os.db`.
1. **Cách đơn giản (ít sửa nhất)**: build binary Rust thành sidecar cùng tên:
   `cargo build --release -p opc-api` → copy thành `apps/desktop/src-tauri/binaries/api-server-x86_64-pc-windows-msvc.exe` (đúng quy ước đặt tên target triple của Tauri). `main.rs` gần như giữ nguyên.
2. **Cách gọn hơn**: biến `opc-api` thành thư viện, chạy axum trong tiến trình Tauri (`tauri::async_runtime::spawn`), không còn sidecar.
3. Trong `tauri.conf.json`: **xoá** `resources` `binaries/query_engine-windows.dll.node` (đây là file Prisma/Node). Giữ DB SQLite nếu cần seed (`binaries/data/company_os.db`) nhưng phải sinh từ migration Rust.
4. Giữ CSP đang cho phép `localhost:8000` (Rust cũng chạy cổng 8000) — không cần đổi.
5. Thay script `build:sidecar` ở `package.json` gốc (đang dùng `esbuild` + `@yao-pkg/pkg` để đóng gói Node) bằng lệnh `cargo build --release -p opc-api` + bước copy file.

### Bước B4 — Scripts gốc `package.json`
- Xoá hoặc đổi: `dev:api`, `db:generate`, `db:migrate`, `db:seed`, `bootstrap:founder`, `build:sidecar` → trỏ sang `cargo …` (ví dụ `"dev:api": "cargo run -p opc-api"`, `"db:migrate": "cargo run -p opc-api -- migrate"`, `"db:seed": "cargo run -p opc-api -- seed"`, `"bootstrap:founder": "cargo run -p opc-api -- bootstrap-founder"`).
- Bỏ `services/*` khỏi `workspaces` (package.json) và `packages:` (pnpm-workspace.yaml) **sau khi** đã xoá thư mục ở Bước B6.
- Bỏ devDependency `esbuild` nếu không còn dùng.

### Bước B5 — Biến môi trường (`.env.example`)
- Gỡ các biến chỉ Node dùng (ví dụ cấu hình Prisma/`DB_PROVIDER=sqlserver` nội bộ nếu đã bỏ) và chú thích "services/api".
- Bổ sung biến Rust đang đọc: `PORT`, `CORS_ORIGIN`, `DB_PROVIDER` (`postgresql`|`sqlite`), `DATABASE_URL`, `JWT_SECRET`, `FOUNDER_EMAIL`, `FOUNDER_PASSWORD`, `AGENT_WORKER_POLL_MS`, `EXPORTS_DIR`, `LLM_*`, `MODEL_*_COST_PER_MTOK`, `ZALO_SIDECAR_URL` (nếu giữ bridge).
- Lưu ý: Rust đọc `.env` ở thư mục chạy (`dotenvy::dotenv()`); Node từng đọc cả `services/api/.env`. Gộp về một `.env` gốc.

### Bước B6 — Xoá code Node
Thực hiện trên nhánh `chore/remove-node-backend`, mỗi nhóm một commit:
1. **Frontend đang dùng `@ai-opc/shared`** (22 chỗ import trong `apps/web/src`). Trước khi xoá `packages/shared`:
   - Chuyển import sang types sinh từ Rust (`crates/opc-types/bindings/*.ts`, sinh bằng `ts-rs`), hoặc giữ `packages/shared` làm lớp re-export mỏng. **Đừng xoá `packages/shared` cho đến khi `pnpm --filter @ai-opc/web build` xanh với nguồn types mới.**
   - Dọn file trùng `apps/web/src/lib/fileParser.js` / `fileParser.ts` và `packages/shared/src/fileParser.ts` nếu chỉ phục vụ backend cũ (kiểm tra trước).
2. `git rm -r services/api` (gồm `src/`, `migrations/`, `scripts/`, `Dockerfile`, `package.json`, `tsconfig.json`, thư mục `prisma/`).
   - Nếu chọn giữ Zalo bridge: **trước đó** copy tối thiểu `zaloQrBridge`/`zaloInbound`/`zca-js` sang `services/zalo-bridge/` và dọn thành dịch vụ riêng.
3. Cập nhật `pnpm-workspace.yaml` và `package.json` (bỏ `services/*` nếu không còn gì, hoặc chỉ còn `services/zalo-bridge`), rồi `pnpm install` để sinh lại `pnpm-lock.yaml` (lockfile sẽ mất mục `services/api`).
4. `.gitignore`: gỡ các dòng `services/api/...`, thêm `target/` nếu chưa có, giữ `exports/`, `data/`.
5. Xoá cơ chế fallback còn sót (Bước B1) và bất kỳ tham chiếu `8001`/`NODE_FALLBACK_URL`.

### Bước B7 — Tài liệu
- `README.md`: cập nhật sơ đồ cấu trúc (bỏ dòng `services/api Node.js`, ghi `crates/opc-api Rust`), phần "Yêu cầu môi trường" (Rust toolchain bắt buộc cho backend; Node/pnpm chỉ cho `apps/web`), và các mục "Chạy nhanh" dùng lệnh `cargo`.
- Sửa nguyên tắc phát triển số 1 (hiện trỏ `services/api/src/modules/governance/toolGateway.ts`) thành `crates/opc-core/src/governance.rs`.
- Cập nhật `apps/desktop/README.md` (không còn đóng gói Node sidecar).
- Thêm mục "Quy tắc cho AI Agent" (Mục 1 của tài liệu này) vào README hoặc `CLAUDE.md`/`AGENTS.md` để agent không còn nhầm backend.

### Bước B8 — CI
- Job backend: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test --workspace`.
- Job web: `pnpm install --frozen-lockfile`, `pnpm --filter @ai-opc/web build`.
- Bỏ mọi job còn gọi `@ai-opc/api`.

### Bước B9 — Nghiệm thu sau khi xoá (smoke test nghiệp vụ)
Chạy từ DB sạch rồi từ bản sao dữ liệu thật:
```bash
cargo run -p opc-api -- migrate
cargo run -p opc-api -- seed
cargo run -p opc-api -- bootstrap-founder --email <mail> --password <mk>
cargo run -p opc-api &            # kiểm tra GET /health → engine: rust
pnpm --filter @ai-opc/web dev     # đăng nhập, dùng thử cockpit
```
Checklist chức năng (so với hành vi Node):
- [ ] Đăng nhập mật khẩu, 2FA (setup/enable/verify), Google (nếu còn bật).
- [ ] `/goal` → AI-COO chia task → Agent nhận task → gọi tool qua gateway → tạo Decision Package khi rủi ro cao → Founder duyệt/từ chối.
- [ ] Kanban task: trash/restore/requeue/internal-review/chỉnh deliverable.
- [ ] Agent: tạo/sa thải/thuê lại, ngân sách, reset chi phí, phân quyền tool.
- [ ] Audit log chỉ đọc (không có UPDATE/DELETE).
- [ ] Knowledge: tải PDF/DOCX/XLSX, cắt đoạn, tìm kiếm ngữ nghĩa.
- [ ] Datasource khách sạn: kiểm tra kết nối, đọc/ghi whitelist, describe schema.
- [ ] Thông báo: Telegram/Zalo Bot gửi và **nhận lệnh**; email; Zalo cá nhân (nếu giữ bridge).
- [ ] Báo cáo PDF tải về được qua `/api/reports/download`.
- [ ] Cron: reset chi phí tháng, periodic jobs chạy đúng lịch.
- [ ] WebSocket `/ws` đẩy sự kiện realtime lên cockpit.
- [ ] Desktop: cài bản NSIS, mở app, backend Rust tự lên, không cần Node trên máy.
- [ ] Docker compose 1-click chạy được.

### Bước B10 — Merge và theo dõi
- PR `chore/remove-node-backend` → `main`, đặt tag `rust-only-v1` sau khi merge.
- Giữ nhánh `ai_opc_v1` và tag `pre-node-removal` ít nhất 1–2 tháng làm đường lui.

---

## Rollback
- Trước khi merge: bỏ nhánh; `main` không bị ảnh hưởng.
- Sau khi merge: `git revert` merge commit, hoặc `git checkout pre-node-removal -- services/api package.json pnpm-workspace.yaml pnpm-lock.yaml docker-compose.yml`, đặt lại `NODE_FALLBACK_URL`, build lại.
- Dữ liệu: schema DB do migration Rust quản lý; trước khi cắt hẳn, sao lưu DB và chạy thử restore.

## Rủi ro chính
1. **Agent Worker/Reasoner** (≈4.500 dòng Node so với ~200 dòng Rust): dễ lệch hành vi tinh vi → cần test hợp đồng + chạy song song.
2. **Zalo cá nhân**: không có bản Rust; hoặc giữ bridge Node nhỏ, hoặc bỏ tính năng.
3. **Prisma ↔ sqlx**: kiểu dữ liệu ngày giờ, boolean SQLite, JSON; migration 002 có thể chưa gộp.
4. **Báo cáo PDF tiếng Việt**: bắt buộc nhúng font Unicode.
5. **Frontend phụ thuộc `@ai-opc/shared`**: đổi nguồn types phải build web xanh trước khi xoá.

## Mẫu chỉ dẫn ngắn cho AI Agent
> Backend chính của dự án là Rust ở `crates/opc-api`. Không chạy `pnpm dev:api` và không sửa `services/api`. Chạy API bằng `cargo run -p opc-api`, kiểm tra `GET /health` phải có `"engine":"rust"`. `services/api` chỉ là bản tham chiếu hành vi cũ đang chờ xoá theo tài liệu `HUONG_DAN_GO_BO_NODEJS_BACKEND.md`. Không xoá `services/api` cho đến khi toàn bộ mục ở Bước A5 được tick.
