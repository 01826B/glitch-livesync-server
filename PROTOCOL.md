# LiveSync 프로토콜 v3

클라이언트 연동에 필요한 내용만 적는다. 예시 값은 모두 가짜다.

- 모든 API는 `/api/live/v3/` 아래에 있다. v1과 v2 주소는 404다.
- 요청과 응답 본문은 JSON이다. GET과 HEAD를 뺀 모든 요청은 본문이 없어도 `Content-Type: application/json`이 필요하다.
- 표에 없는 요청 필드가 있으면 거절한다.
- `Origin` 헤더를 보내면 서버의 공개 주소와 같아야 한다.
- 리비전, 세대, 시퀀스는 10진수 문자열이다. E2EE의 `generation`, `version`, `expires`만 정수다.
- 시각은 RFC 3339 UTC다. base64url은 패딩을 쓰지 않는다.
- 커서, 페이지, 토큰, ID는 뜻을 해석하지 않고 그대로 보관한다.

## 1. 경로

### 앱

| 메서드 | 경로 | 인증 | 용도 |
|---|---|---|---|
| GET | `/health` | 없음 | 서버와 DB 상태 |
| GET | `/api/live/v3/info` | 없음 | 버전과 지원 기능 |
| POST | `/api/live/v3/register` | 없음 | 가입 |
| POST | `/api/live/v3/login` | 없음 | 로그인 |
| POST | `/api/live/v3/refresh` | 없음 | 토큰 갱신 |
| POST | `/api/live/v3/passkeys/start` | 없음 | 패스키 로그인 시작 |
| POST | `/api/live/v3/passkeys/exchange` | 없음 | 패스키 로그인 결과 받기 |
| POST | `/api/live/v3/logout` | Bearer | 현재 기기 로그아웃 |
| POST | `/api/live/v3/device-key` | Bearer | 기기 키 교체 |
| GET, PATCH, DELETE | `/api/live/v3/account` | Bearer | 계정 조회, 아이디 변경, 삭제 |
| POST | `/api/live/v3/password` | Bearer | 비밀번호 변경 |
| GET | `/api/live/v3/devices` | Bearer | 기기 목록 |
| PATCH | `/api/live/v3/devices/current` | Bearer | 현재 기기 이름 변경 |
| DELETE | `/api/live/v3/devices/{id}` | Bearer | 기기 로그아웃 |
| POST | `/api/live/v3/snapshot` | Bearer | 전체 상태 |
| POST | `/api/live/v3/pull` | Bearer | 변경분 받기 |
| POST | `/api/live/v3/push` | Bearer | 변경 보내기 |
| POST | `/api/live/v3/replace-library` | Bearer | 라이브러리 전체 교체 |
| GET | `/api/live/v3/events` | Bearer | WebSocket |
| GET | `/api/live/v3/summary` | Bearer | 계정 합계 |
| GET, DELETE | `/api/live/v3/works` | Bearer | 작품 목록, 작품 기록 삭제 |
| GET | `/api/live/v3/traffic` | Bearer | 데이터 사용량 |
| POST | `/api/live/v3/e2ee-fresh/{동작}` | Bearer | E2EE. 동작은 7~9절 |
| POST | `/api/live/v3/e2ee/{동작}` | Bearer | 폐기됨. 항상 410 `e2ee_fresh_required` |

`e2ee-fresh` 동작: `state`, `commit`, `request`, `challenge`, `reveal`, `answer`, `confirm`, `approve`, `reject`, `cancel`, `reset`, `reset-start`, `reset-exchange`, `reset-cancel`.
폐기된 `e2ee` 동작: `state`, `commit`, `request`, `challenge`, `reveal`, `answer`, `confirm`, `approve`, `reject`, `cancel`.

### 브라우저

쿠키로 인증하고 모든 `/web/` 요청에 `X-Live-Sync-Web: 1`이 필요하다. GET과 HEAD가 아니면 `Origin`도 필요하다.
같은 이름의 앱 경로와 요청 형식이 같다. 단, 로그인은 토큰 대신 쿠키를 준다.

| 메서드 | 경로 |
|---|---|
| POST | `/api/live/v3/web/register`, `/api/live/v3/web/login`, `/api/live/v3/web/logout`, `/api/live/v3/web/password` |
| GET, PATCH, DELETE | `/api/live/v3/web/account` |
| GET | `/api/live/v3/web/devices`, `/api/live/v3/web/summary`, `/api/live/v3/web/traffic`, `/api/live/v3/web/passkeys` |
| DELETE | `/api/live/v3/web/devices/{id}`, `/api/live/v3/web/passkeys/{id}` |
| POST | `/api/live/v3/web/passkeys/register/begin`, `/api/live/v3/web/passkeys/register/finish` |
| POST | `/api/live/v3/web/passkeys/login/begin`, `/api/live/v3/web/passkeys/login/finish` |
| POST | `/api/live/v3/web/passkeys/app` |
| GET | `/api/live/v3/web/admin/insights`, `/api/live/v3/web/admin/accounts` (관리자) |
| GET, DELETE | `/api/live/v3/web/admin/accounts/{id}` (관리자) |
| GET | `/`, `/account.js`, `/account.css`, `/passkeys.js`, `/passkeys/app` (화면 파일, 인증 없음) |

## 2. 서버 기능 확인

`GET /api/live/v3/info`

```json
{"protocol":3,"protocols":[3],"version":"v0.0.0","commit":"0000000","sync_ready":true,
 "capabilities":["accounts","sync_v3","library_replace"]}
```

기능을 쓰기 전에 `capabilities`에 이름이 있는지 확인한다.

| 이름 | 뜻 |
|---|---|
| `library_replace` | `replace-library` |
| `account_works`, `traffic_stats` | `works`, `traffic` |
| `device_keys`, `device_names` | `device-key`, `devices/current` |
| `login_id` | 이메일이 아닌 아이디 |
| `passkeys` | 패스키 |
| `lenient_identity`, `progress_delta_v1`, `field_delta_v1`, `compact_receipt_v1`, `ws_changes_v1` | 6절의 선택 기능 |
| `snapshot_kinds_v1` | `snapshot`의 `kinds` |
| `client_settings`, `setting_entries`, `browse_pins` | `client.*` 설정, 소스별 설정, `browse_pin.*` |
| `custom_cover` | 작품 필드 `cover` |
| `e2ee_sas_v1`, `e2ee_fresh_v1` | 둘 다 있어야 7~8절을 쓴다 |
| `e2ee_state_known_v1` | 7절 `state`의 `known` |
| `e2ee_reset_v1`, `e2ee_reset_passkey_v1` | 9절 초기화, 패스키 확인 |

나머지 이름은 서버가 받는 설정 묶음을 가리킨다.

## 3. 인증

앱은 `Authorization: Bearer <토큰>`을 보낸다. 토큰은 두 종류다.

| 토큰 | 형식 | 수명 |
|---|---|---|
| `api_key` | `ls2_` + 43자 | 로그아웃하거나 교체할 때까지 |
| `access_token` | 43자 | 15분 |

### 가입과 로그인

- 아이디는 소문자로 바꿔 저장한다. 이메일이거나 영문·숫자·`_`·`-`·`.` 3~64자다.
- 새 비밀번호는 15자 이상, 1024바이트 이하다.
- `register`: `{"email","password"}` → 202 `{"accepted":true}`. 이미 있는 아이디도 같은 응답이다.
- 가입한 계정은 관리자가 아니다. 서버 운영자가 가입한 뒤 서버에서 `mangayomi-livesync grant-admin <아이디>`를 실행하고 그 계정의 비밀번호를 입력해 관리자 한 명을 정한다.
- `login`: `{"email","password","device_name"}` → 200. `device_name`은 1~100바이트다.

```json
{"account_id":"ACCOUNT","device_id":"DEVICE","email":"reader","is_admin":false,
 "access_token":"ACCESS","refresh_token":"REFRESH","api_key":"ls2_KEY",
 "access_expires":"2030-01-01T00:15:00Z","refresh_expires":"2030-04-01T00:00:00Z"}
```

로그인할 때마다 새 기기가 생긴다. 계정당 20개를 넘으면 409 `device_limit`이다.

### 토큰 갱신

`refresh`: `{"refresh_token"}` → 로그인과 같은 응답에서 `api_key`만 없다. `refresh_token`은 90일 동안 한 번만 쓴다.
응답을 잃으면 60초 안에 같은 토큰으로 다시 요청해 같은 토큰을 받는다. 그 뒤에 다시 쓰면 401 `refresh_reused`이고 그 기기는 로그아웃된다. 서버가 재시작된 뒤의 재요청도 마찬가지다.

`device-key`: `{"api_key":"ls2_..."}` → `{"ok":true,"device_id"}`. 앱이 만든 임의의 32바이트를 base64url로 바꿔 `ls2_` 뒤에 붙인다. 이전 키는 바로 무효가 된다.

### 패스키 로그인

1. 앱이 32바이트 난수를 base64url로 바꿔 `code_verifier`를 만든다. `code_challenge = base64url(SHA256(code_verifier 문자열))`.
2. `passkeys/start`: `{"device_name","code_challenge"}` → `{"flow","authorization_url","expires_in":600}`.
3. 브라우저로 `authorization_url`을 연다.
4. `passkeys/exchange`: `{"flow","code_verifier"}` → 끝나기 전에는 `{"pending":true}`, 끝나면 로그인과 같은 응답. 결과는 한 번만 준다.

### 계정과 기기

| 요청 | 본문 | 응답 |
|---|---|---|
| GET `account` | | `{"account_id","device_id","email","is_admin"}` |
| PATCH `account` | `{"username","password"}` | `{"account_id","email"}` |
| DELETE `account` | `{"password"}` | `{"ok":true}` |
| POST `password` | `{"password","new_password"}` | `{"ok":true}`. 다른 기기는 로그아웃되지 않는다 |
| GET `devices` | | `{"devices":[...]}` |
| PATCH `devices/current` | `{"name"}` | `{"name"}` |
| DELETE `devices/{id}`, POST `logout` | `{}` | `{"ok":true}` |

기기 항목은 `id`, `name`, `last_seen`, `web`, `current`, `auth_type`(`device_key`, `access_token`, `web_session`), `expires_at`이다. `device_key`의 `expires_at`은 `null`이고 `access_token`에는 `access_expires`가 더 있다.

비밀번호가 없는 계정은 최근 5분 안에 패스키로 인증한 세션에서만 계정을 바꿀 수 있다. 아니면 403 `reauthentication_required`다.

## 4. 데이터 모델

### 대상

| `kind` | 필요한 값 |
|---|---|
| `work` | `source_key`, `url` |
| `chapter` | `source_key`, `work_url`, `url` |
| `category` | `url` (1~128바이트 ID) |
| `settings` | `url`은 `glitch` 또는 `reader` |

`source_key`는 1~512바이트다. 작품과 회차의 URL은 4096바이트 이하이고 숫자만 있거나, `/`로 시작하거나, `http(s)://` 주소다. 서버는 스킴과 호스트를 소문자로 바꾸고 기본 포트와 `#` 뒤를 지운다. 잘못된 `%` 표기는 거절한다(`lenient_identity`는 6절).

### 상태

```json
{"id":"STATE","entity":{"kind":"work","source_key":"example","url":"/work/1"},
 "generation":"1","read_generation":"1","revision":"12","lifecycle_revision":"11","deleted":false,
 "fields":{"favorite":{"revision":"12","value":true}}}
```

- `revision`은 이 상태가 마지막으로 바뀐 계정 리비전이다. 필드마다 자기 `revision`이 있다.
- 회차에는 작품의 `generation`인 `work_generation`이 더 있다.
- `progress`에는 기기 ID별 최근 위치 `candidates`가 있을 수 있다. 값은 `{"device_seq","revision","value"}`이고 최대 20개다.
- 별칭이 있으면 `aliases`에 대상 배열이 들어간다.
- 삭제된 상태는 `deleted:true`이고 `fields`가 비어 있다. 작품이 삭제되면 그 회차도 삭제된 것으로 본다.

### 필드

값 하나는 128 KiB 이하다. 객체는 빈 값이 아니어야 하고 표에 없는 키를 넣을 수 없다.

| 대상 | 필드 | 값 |
|---|---|---|
| work | `favorite` | 불리언 |
| work | `categories` | 문자열 배열 (100개, 각 1~128바이트) |
| work | `cover` | 표준 base64 문자열, 98304바이트 이하. 빈 문자열은 해제 |
| work | `metadata` | `name`, `image_url`, `description`, `author`, `artist`, `status`, `item_type`, `genres`, `source_id`, `source_name`, `source_lang`, `source_repo`, `date_added` |
| work | `history` | `{"chapter_url","at"}` |
| chapter | `bookmark` | 불리언 |
| chapter | `metadata` | `name`, `date_upload`, `scanlator`, `thumbnail_url`, `description` |
| chapter | `read_state` | `{"read":true,"generation":"1"}`. `generation`은 상태의 `read_generation` |
| chapter | `progress` | `{"kind":"page","position":3,"total":20}`. `kind`는 `page`, `milliseconds`, `text` |
| chapter | `history` | `{"at","reading_seconds"}` |
| category | `metadata` | `name`, `position`, `hidden`, `update`, `item_type` |
| settings | `preference.<이름>` | `{"value": ...}` |

- `status`, `position`, `total`, `reading_seconds`는 0 이상의 정수다. `hidden`, `update`는 불리언, `genres`는 문자열 배열(100개, 각 256바이트), 나머지는 32768바이트 이하 문자열이다.
- `total`이 0이 아니면 `position`은 `total`을 넘을 수 없다.
- `item_type`은 `manga`, `anime`, `novel`이다. 없거나 다른 값이면 서버에 저장된 종류를 유지한다.

### 설정

`reader`에는 `reader_mode`, `reader_direction`, `scale_type`, `show_page_number`, `smooth_page_transition`, `sni_fragmentation`, `ignore_certificate_errors`만 있다. 앞의 셋은 0~10 정수, 나머지는 불리언이다.

`glitch`는 정해진 이름만 받는다. 이름과 값의 범위는 `src/settings.rs`의 `valid_setting`이 정한다. 이름이 정해져 있지 않은 설정은 다음과 같다.

| 이름 | 값 |
|---|---|
| `client.<키>` | 앱이 정한 JSON, 64 KiB 이하. 키는 소문자로 시작하는 영문 소문자·숫자·`_`·`.` 96자 이하. `client.e2ee.`는 거절한다 |
| `extension_exit.<소스 ID>`, `extension_reading.<소스 ID>`, `extension_upscale.manga.<소스 ID>`, `extension_upscale.video.<소스 ID>` | 소스별 값. `null`은 삭제 |
| `browse_pin.<64자리 소문자 16진수>` | `true` 또는 `null`(삭제) |
| `title_ocr.<해시>`, `title_upscale.<해시>` | `{"source_key","url","value"}`. 해시는 `hex(SHA256(source_key + "\n" + url))` |
| `extension.<64자리 소문자 16진수>` | `{"source","key","type","value"}` |

소스별 설정과 묶음 설정 `extension_exit`, `extension_reading`, `extension_upscale`은 서버가 서로 맞춘다.

## 5. 동기화

### 순서

1. `snapshot`을 `next_page`가 빌 때까지 받아 상태, `cursor`, `library_epoch`, `sequence`를 저장한다.
2. WebSocket을 연결한다. `ready`의 `cursor`가 저장한 커서와 다르면 `pull`한다.
3. 바뀐 내용은 `push`로 보낸다. 응답에 `next_cursor`가 있으면 그 커서를 저장하고, 없으면 `pull`한다.
4. 다른 기기의 변경은 `changed` 알림이나 주기적인 `pull`로 받는다.

상태를 모두 저장한 뒤에 커서를 옮긴다. 커서를 보내면 서버는 그 지점까지 받은 것으로 본다.

### snapshot

`{}` 또는 `{"page":"PAGE"}`

```json
{"items":[],"next_page":"","cursor":"CURSOR","library_epoch":"EPOCH","sequence":"0"}
```

`cursor`는 마지막 페이지에만 있다. 페이지는 첫 요청부터 30분 동안 쓸 수 있고, 지나면 410 `snapshot_expired`다. `library_epoch`은 빈 문자열일 수 있으며 그대로 보낸다.

일부 종류만 받으려면 `{"kinds":["settings"]}`를 보낸다. 값은 `work`, `chapter`, `category`, `settings`이고 빈 배열과 중복은 400 `invalid_request`다. 다음 페이지는 `page`만 보내며 종류는 토큰이 기억한다. 일부만 받은 결과로는 이어서 동기화할 수 없으므로 `cursor`는 모든 페이지에서 빈 문자열이다.

### pull

`{"cursor":"CURSOR","library_epoch":"EPOCH"}`

```json
{"changes":[],"next_cursor":"CURSOR","has_more":false}
```

`changes`는 바뀐 대상의 최신 상태다. `has_more`가 참이면 `next_cursor`로 계속 받는다. 한 번에 최대 1000개, 약 2 MiB다. 이어 받는 페이지와 0.7.30 이하 서버의 커서로 받는 첫 `pull`에는 짧은 상태가 없다.

### push

```json
{"id":"BATCH_ID_0000000001","sequence":"1","cursor":"CURSOR","library_epoch":"EPOCH",
 "groups":[{"entity":{"kind":"chapter","source_key":"example","work_url":"/work/1","url":"/chapter/1"},
   "generation":"1","work_generation":"1",
   "changes":[{"id":"CHANGE_ID_000000001","field":"progress","base_revision":"0","operation":"set",
     "value":{"kind":"page","position":3,"total":20}}]}]}
```

| 필드 | 규칙 |
|---|---|
| `id` | 16~128자 영문·숫자·`-`·`_`. 배치와 변경마다 새로 만든다 |
| `sequence` | 기기별로 커지는 양의 정수. 첫 값은 `snapshot`의 `sequence`보다 크게 한다 |
| `generation`, `work_generation` | 앱이 알고 있는 상태의 값. 새 대상은 `"1"`이고 회차의 `work_generation`은 작품의 `generation` |
| `base_revision` | 앱이 알고 있는 필드의 `revision`. 없으면 `"0"` |
| `operation` | `set`, `delete`, `readd`, `alias` |
| `observed_at` | 선택. 64바이트 이하 문자열 |

- 본문은 압축을 푼 뒤에도 1 MiB 이하이고 `Content-Encoding: gzip`을 쓸 수 있다. 그룹이 둘 이상이면 변경은 합쳐서 1000개까지다.
- 회차보다 작품을 먼저 보낸다. 작품이 없으면 `missing_work`다.
- `delete`, `readd`, `alias`의 `field`는 `lifecycle`이고 `base_revision`은 `lifecycle_revision`이다.
- `readd`는 삭제된 대상을 되살리고 `generation`과 `read_generation`을 1씩 올린다. 되살린 작품의 회차는 새 `work_generation`, `generation:"1"`, `base_revision:"0"`으로 다시 보낸다.
- `alias`의 `value`는 같은 대상을 가리키는 다른 주소다. 종류, `source_key`, `work_url`이 같아야 하고 32개까지다.
- `read_state`를 `read:false`로 바꾸면 `read_generation`이 1 오른다.

```json
{"id":"BATCH_ID_0000000001","sequence":"1","next_cursor":"CURSOR",
 "acks":[{"id":"CHANGE_ID_000000001","status":"accepted","revision":"13","state_id":"STATE"}],
 "states":[]}
```

`states`에는 관련 상태의 최신 값이 들어간다. `next_cursor`는 보낸 커서가 서버의 최신 리비전과 같았을 때만 있다.

| `status` | 뜻과 처리 |
|---|---|
| `accepted` | 반영됨. 이미 같은 값이어도 이 상태다 |
| `conflict` | 다른 기기가 먼저 바꿨다. `states`의 값과 합친 뒤 새 `base_revision`으로 다시 보낸다 |
| `stale_deleted` | 삭제됐거나 세대가 바뀌었다. 받은 상태를 따른다 |
| `invalid` | 받을 수 없는 변경. 그대로 다시 보내지 않는다 |

| `reason` | 뜻 |
|---|---|
| `base_revision` | `base_revision`이 현재 값과 다르다 |
| `stale_read_generation` | `read_state`의 `generation`이 다르다 |
| `media_mismatch` | 작품 종류가 저장된 것과 다르다. 그 작품과 회차의 변경을 모두 반영하지 않는다 |
| `missing_work`, `missing_entity` | 작품이나 대상이 없다 |
| `invalid_mutation`, `invalid_field`, `invalid_lifecycle`, `invalid_alias`, `alias_limit` | 형식이나 한도 위반 |
| `e2ee_sas_required` | `client.e2ee.*` 설정은 받지 않는다 |

- `progress`가 충돌하면 값은 바뀌지 않지만 보낸 위치가 `candidates`에 남는다. 보여 줄 위치는 앱이 고른다.
- `settings`의 `glitch`는 `base_revision`이 달라도 나중에 온 값으로 바뀐다.

### 재시도

응답을 잃으면 같은 본문을 그대로 다시 보낸다. 서버는 기기의 마지막 배치 결과를 돌려준다. 재시도 응답에 `resnapshot:true`가 있으면 `states`가 너무 커서 빠진 것이므로 `snapshot`을 받는다. 같은 `sequence`나 `id`로 다른 내용을 보내면 409 `batch_id_reused`, 이미 지난 `sequence`면 409 `batch_sequence`다. 409에서는 배치 전체가 반영되지 않는다.

### 라이브러리 교체

작품, 회차, 분류를 한꺼번에 바꾼다. 설정은 유지된다. `id`는 교체 한 번에 하나를 쓴다.

| 순서 | 본문 |
|---|---|
| 시작 | `{"id","action":"begin"}` |
| 올리기 | `{"id","action":"upload","part":0,"batch":{"groups":[...]}}` |
| 확정 | `{"id","action":"commit","count":1}` |
| 취소 | `{"id","action":"abort"}` |

- `part`는 0부터 빈 번호 없이 511까지다. 조각마다 변경 1~1000개이고 `set`만 쓴다. 회차에는 `work_generation:"1"`을 넣고 작품보다 뒤에 둔다. `base_revision`은 서버가 정한다.
- 응답은 `{"library_epoch","committed","part"}`다. 이미 확정한 `id`로 다시 확정하면 `{"library_epoch","committed":true}`를 받는다.
- 마지막 요청부터 24시간이 지나면 409 `replacement_expired`다.
- 확정하면 모든 기기의 커서가 무효가 되고 `library_epoch`이 바뀐다. 모든 기기가 `snapshot`부터 다시 받는다.
- 오류 본문은 `{"error","replacement_id","action","part","reason"}`이다.

### WebSocket

`GET /api/live/v3/events`에 Bearer 헤더로 연결한다. 쿼리는 쓸 수 없다.

```json
{"type":"ready","cursor":"CURSOR"}
{"type":"changed","cursor":"CURSOR"}
```

- 저장한 커서와 `cursor`가 같으면 받을 것이 없다. `ready`의 `cursor`가 비어 있으면 `pull`한다.
- 자기 기기의 `push`는 알리지 않는다. 작품 기록 삭제와 라이브러리 교체는 자기 기기에도 알린다.
- 앱은 텍스트나 바이너리를 보내지 않는다. 보내면 끊는다. 서버는 15초마다 ping을 보내고 5초 안에 pong이 없으면 끊는다.
- 토큰이 무효가 되거나, 토큰이나 키를 교체하거나, 서버가 종료되면 끊는다. 다시 연결하고 `ready`부터 처리한다.
- 놓친 알림은 다시 보내지 않으므로 연결 중에도 주기적으로 `pull`한다. 계정당 연결은 40개까지다.

## 6. 선택 기능

요청과 WebSocket 연결에 `X-Live-Sync-Features: 이름,이름`을 보내면 켜진다.

| 이름 | 효과 |
|---|---|
| `lenient_identity` | 엄격한 URL 규칙에 맞지 않는 주소도 주고받는다. 켜지 않으면 그런 작품과 회차는 `snapshot`과 `pull`에서 빠진다 |
| `progress_delta_v1` | `pull`에서 진행 위치만 바뀐 상태를 짧게 받는다 |
| `field_delta_v1` | `pull`에서 바뀐 필드만 받는다. `compact_receipt_v1`이나 `ws_changes_v1`과 함께 켜면 `push`의 `states`와 `changed`도 같다. `progress_delta_v1`보다 우선한다 |
| `compact_receipt_v1` | 보낸 커서가 최신이고 모두 `accepted`일 때 `push`의 `states`를 짧게 받는다 |
| `ws_changes_v1` | `changed`에 `from_cursor`, `library_epoch`, `changes`를 함께 받는다. 짧은 형식은 `progress_delta_v1`이나 `field_delta_v1`도 켜야 쓴다 |

짧은 상태에는 `"delta":true`가 있고 `fields`에는 `progress`만 있다. `id`, `generation`, `work_generation`이 같은 저장된 서버 상태에 `progress`만 바꿔 넣는다. 맞는 상태가 없으면 `progress_delta_v1` 없이 다시 `pull`한다.

`field_delta_v1`의 짧은 상태에는 `progress` 대신 바뀐 필드가 모두 있다. `lifecycle_revision`도 같은 저장된 서버 상태에 받은 필드를 덮어쓰고 나머지는 받은 값을 쓴다. 없는 필드는 바뀌지 않은 것이다. 삭제, 되살리기, 세대 변경처럼 차이만으로 맞출 수 없으면 전체 상태가 온다. 맞는 상태가 없으면 이 기능 없이 같은 커서로 다시 `pull`한다. 같은 `push`를 다시 보내도 전체 상태를 받는다.

`field_delta_v1`을 처음 켤 때는 이 기능 없이 `has_more`가 거짓이 될 때까지 `pull`한 다음에 켠다.

`changes`는 `from_cursor`가 저장한 커서와 같고 `library_epoch`도 같을 때만 반영한다. `cursor`가 저장한 커서와 같으면 중복이다. 그 밖에는 `pull`한다. 128 KiB를 넘는 변경은 `cursor`만 온다.

## 7. E2EE 신뢰 영역

서버는 암호화된 묶음과 공개키만 보관한다. 모든 계산과 확인은 앱이 한다.

- `JSON(x)`는 공백 없는 UTF-8 JSON이고 배열 순서를 지킨다. 서명과 해시는 이 바이트로 계산한다.
- 바이너리 값은 정규형 base64url이다. 다른 표기는 거절한다.
- `account`와 `device`는 로그인 응답의 ID다.
- `generation`과 `version`은 1부터 9007199254740991까지다.

| 값 | 길이(바이트) |
|---|---|
| `verify_key` (Ed25519 공개키) | 32 |
| `vault` | 28~65536 |
| `recovery` | 60 |
| `signature` (Ed25519) | 64 |
| `id`, `nonce`, `commitment`, `public_key`, `mac` | 32 |
| `box` | 48 |

서명 키의 씨앗은 `HMAC-SHA256(마스터 씨앗, "e2ee_fresh_v1/sign")`이다. `vault`와 `recovery`의 안쪽 형식은 앱끼리의 약속이며 서버는 길이만 확인한다.

### state

`{}` →

```json
{"domain":"e2ee_fresh_v1","generation":1,"version":1,"verify_key":"KEY","vault":"VAULT",
 "recovery":"RECOVERY","requests":[],"approvals":[]}
```

등록 전에는 `generation`과 `version`이 0이고 문자열은 비어 있다. `domain`이 다르거나 없으면 쓰지 않는다.

- `requests`: 진행 중인 승인 요청. `id`, `generation`, `device_id`, `expires`, `server`, `nonce`와 단계별 본문 `challenge`, `reveal`, `answer`, `confirm`. 아직 없는 단계는 `null`이고, 있는 단계에는 보낸 기기의 `device_id`가 붙는다.
- `approvals`: 이 기기의 요청에 대한 승인. `id`, `generation`, `public_key`, `box`, `signature`, `device_id`.

이미 확인한 볼트가 있으면 `{"known":{"generation":1,"version":1,"hash":"HASH"}}`를 보낼 수 있다. 세 값이 모두 서버와 같으면 `verify_key`, `vault`, `recovery` 대신 `"unchanged":true`가 온다. 다르면 전체 응답이다. 형식이 틀리면 400 `invalid_e2ee`다.

```text
HASH = base64url(SHA-256(verify_key + "." + vault + "." + recovery))
```

세 값은 응답에서 받은 문자열 그대로 쓴다. 번호가 같아도 서버를 백업에서 복원하면 내용이 다를 수 있으므로 `hash`는 뺄 수 없다.

### commit

`{"generation","version","verify_key","vault","recovery","legacy":[],"signature"}` → `{}`

```text
서명 = ["e2ee_fresh_v1", account, device, "commit", generation, version, verify_key, vault, recovery, []]
```

| 경우 | 규칙 |
|---|---|
| 첫 등록 | `generation` 1, `version` 1. 새 `verify_key`로 서명 |
| 내용 변경 | `generation` 그대로, `version` + 1. `verify_key`와 `recovery`는 그대로 |
| 키 교체 | 둘 다 + 1. `verify_key`, `vault`, `recovery`를 모두 바꿈. 진행 중인 요청과 승인은 무효 |

첫 등록이 아니면 현재 `verify_key`로 서명한다. 맞지 않으면 409 `e2ee_conflict`다. 다시 `state`를 읽는다.

## 8. 기기 승인

새 기기(요청)가 이미 신뢰하는 기기(응답)에서 마스터 키를 받는다.

| 단계 | 보내는 쪽 | 본문 |
|---|---|---|
| `request` | 요청 | `{"id","generation","server","device_id","nonce","expires"}` |
| `challenge` | 응답 | `{"id","generation","commitment","nonce","signature"}` |
| `reveal` | 요청 | `{"id","generation","public_key"}` |
| `answer` | 응답 | `{"id","generation","public_key","mac"}` |
| `confirm` | 요청 | `{"id","generation","mac"}` |
| `approve` | 응답 | `{"id","generation","public_key","box","signature"}` |
| `reject` | 신뢰 기기 | `{"id","generation","signature"}` |
| `cancel` | 요청 | `{"id","generation"}` |

성공하면 모두 200 `{}`다. 상대의 단계는 `state`로 읽는다.

```text
start      = ["e2ee_fresh_v1", server, account, "request", generation, verify_key,
              요청 device, 요청 nonce, expires]
id         = base64url(SHA256(JSON(start)))
commitment = base64url(SHA256(응답 public_key 문자열 || JSON(start)))
challenge 서명 = ["e2ee_fresh_v1", account, 응답 device, "challenge", generation, id, commitment, 응답 nonce]

T    = [...start, id, 응답 device, commitment, 응답 nonce, 요청 public_key, 응답 public_key]
DH   = X25519(내 임시 개인키, 상대 임시 공개키)
K(l) = HKDF-SHA256(IKM=DH, salt=빈 값, info=JSON([l, ...T]), 32바이트)
SAS  = K("sas") 앞 4바이트(big-endian) mod 1000000, 6자리로 0 채움
answer mac  = HMAC-SHA256(K("answer"), JSON(T))
confirm mac = HMAC-SHA256(K("confirm"), JSON(T))

승인 = HPKE PSK 모드(X25519, HKDF-SHA256, AES-128-GCM)로 32바이트 마스터를 암호화
       psk=K("psk"), psk_id=id의 바이트, info=JSON(T), aad=JSON([id, HPKE 임시 공개키])
approve 서명 = ["e2ee_fresh_v1", account, 응답 device, "approve", generation, id, public_key, box]
reject 서명  = ["e2ee_fresh_v1", account, 보내는 device, "reject", generation, id]
```

`approve`의 `public_key`는 HPKE 임시 공개키다. `server`는 앱이 쓰는 서버 주소이며 1~2048바이트다. `expires`는 Unix 초이고 지금부터 300초 이내다.

앱이 반드시 지킬 것:

1. 요청마다 임시 키와 `nonce`를 새로 만든다.
2. 요청 기기는 `reveal` 전에 첫 `challenge`의 서명을 확인하고 고정한다. 응답 기기는 자기 `challenge`와 첫 `reveal`을 고정한다.
3. 두 기기는 `start`를 직접 만들어 서버 주소, 계정, 세대, 키, 기기, `id`를 확인한다. 요청 기기는 `answer`의 공개키가 `commitment`와 맞는지도 확인한다.
4. 잘못된 X25519 공개키와 모두 0인 DH 결과를 거절한다.
5. 상대의 `mac`을 확인하기 전에 다음 단계로 가지 않는다.
6. 두 화면에 직접 계산한 6자리를 보여 주고, 신뢰 기기에서 사용자가 일치를 확인한 뒤에만 `approve`한다.
7. 다르거나 취소하면 임시 키를 지우고, 사용자가 다시 시작할 때만 새로 요청한다.

서버는 `id`, 서명, `commitment`, 순서, 소유자를 확인하지만 **`mac`과 6자리 비교는 확인하지 않는다**. 200 응답을 확인으로 여기지 않는다.

- 단계는 순서대로만 진행한다. 같은 본문의 재시도는 200, 다른 값은 409 `e2ee_conflict`, 다른 기기나 토큰이면 403 `e2ee_request_owner`다.
- `approve`, `reject`, `cancel`은 요청을 끝낸다. 끝난 요청에 다시 보내면 409다.
- 요청이나 응답 기기의 토큰이 바뀌면 그 요청은 쓸 수 없다. 만료 전 요청이 끝난 것까지 합쳐 계정에 100개면 429 `e2ee_busy`다.

계산을 맞춰 볼 시험 값은 `tests/e2ee-sas-vectors.json`과 `tests/e2ee-reset-vectors.json`에 있다.

## 9. E2EE 초기화

모든 신뢰 기기와 복구 키를 잃었을 때 서버의 E2EE 내용을 새 것으로 바꾼다. 일반 동기화와 로그인은 유지된다. 사용자에게 E2EE 내용이 사라진다는 확인을 받는다.

`reset`: `{"generation","version","verify_key","vault","recovery","signature","expires"}`에 `password`와 `reset_proof` 중 하나만 더한다. → `{}`

```text
비밀번호 서명 = ["e2ee_fresh_v1", account, device, "reset", generation, version, verify_key, vault, recovery,
              base64url(SHA256(Bearer 토큰 문자열)), expires]
패스키 서명   = ["e2ee_fresh_v1", account, device, "reset-passkey", generation, version, verify_key, vault, recovery,
              base64url(SHA256(Bearer 토큰 문자열)), expires, base64url(SHA256(reset_proof 문자열))]
```

- 새 `verify_key`로 서명한다. `generation`과 `version`은 현재 값 + 1이고 `verify_key`, `vault`, `recovery`는 모두 새 값이다.
- `recovery`에는 60바이트 난수를 넣는다. `expires`는 지금부터 300초 이내다.
- 보내기 전에 새 씨앗과 예상 `generation`, `version`, `verify_key`를 저장한다. 응답을 잃으면 `state`와 비교해 성공 여부를 판단하고, 자동으로 다시 초기화하지 않는다.

패스키로 확인할 때:

| 요청 | 본문 | 응답 |
|---|---|---|
| `reset-start` | `{"code_challenge","generation","version"}` (현재 값) | `{"flow","authorization_url","expires_in":300}` |
| `reset-exchange` | `{"flow","code_verifier"}` | `{"pending":true}` 또는 `{"reset_proof","expires_in"}` |
| `reset-cancel` | `{"flow"}` | `{}` |

`code_verifier`와 `code_challenge`는 3절과 같다. `reset_proof`는 시작한 기기와 토큰, 그때의 `generation`과 `version`에서만 쓸 수 있다.

## 10. 통계

| 요청 | 응답 |
|---|---|
| GET `summary` | `{"library_works","synced_chapters","read_chapters"}` |
| GET `works?page=0` | `{"works":[...],"has_more"}`. 50개씩, `page`는 0부터 |
| GET `traffic?days=30&offset=540` | `{"timezone","offset_minutes","retention_days","days":[...]}` |

- 작품 항목: `source_key`, `url`, `name`, `source_name`, `accounts`, `favorites`, `readers`, `synced_chapters`, `read_chapters`.
- `days`는 1~90, `offset`은 UTC와의 분 차이(-720~840)다. 날짜 항목은 `day`, `received`, `sent`, `requests`와 기기별 `devices`, 종류별 `kinds`다.
- DELETE `works`: `{"library_epoch","source_key","url"}` → `{"ok":true,"removed":4}`. 작품과 회차 기록을 서버에서 지운다. 지운 것이 있으면 다른 기기의 커서는 410 `cursor_expired`가 된다.

## 11. 오류

본문은 `{"error":"코드"}`다. `Retry-After`가 있으면 그만큼 기다린다.

| 상태 | 코드 | 처리 |
|---|---|---|
| 400 | `invalid_request`, `invalid_batch`, `invalid_replacement`, `invalid_e2ee`, `invalid_page` | 요청을 고친다. `invalid_page`는 `snapshot`을 처음부터 받는다 |
| 400 | `invalid_cursor` | `snapshot`부터 다시 |
| 400 | `invalid_credentials_format`, `invalid_username`, `invalid_password`, `invalid_device_name` | 입력을 고친다 |
| 400 | `passkey_expired`, `passkey_failed` | 패스키를 처음부터 다시 |
| 401 | `unauthorized` | 토큰을 갱신하거나 다시 로그인 |
| 401 | `refresh_reused` | 다시 로그인 |
| 401 | `invalid_credentials` | 비밀번호 확인. 아이디 변경에서는 400 |
| 403 | `origin_rejected`, `forbidden`, `device_required` | 권한이나 주소 확인 |
| 403 | `reauthentication_required` | 패스키로 다시 인증 |
| 403 | `e2ee_signature`, `e2ee_request_owner` | 키, 기기, 토큰 확인 |
| 404, 405 | `not_found`, `method_not_allowed` | 경로 확인 |
| 409 | `library_replaced`, `snapshot_required` | `snapshot`부터 다시 |
| 409 | `batch_id_reused`, `batch_sequence`, `mutation_id_reused`, `identity_conflict` | 배치 전체 거절. 상태와 `sequence`를 다시 받아 새 배치를 만든다 |
| 409 | `replacement_expired`, `replacement_incomplete`, `replacement_committed` | 교체를 확인하거나 새로 시작 |
| 409 | `device_limit`, `username_exists`, `passkey_exists`, `passkey_limit`, `last_login_method`, `admin_protected`, `account_mismatch` | 사용자에게 알림 |
| 409 | `e2ee_conflict` | `state`를 다시 읽는다 |
| 410 | `cursor_expired`, `snapshot_expired` | `snapshot`부터 다시 |
| 410 | `e2ee_fresh_required` | `e2ee-fresh` 사용 |
| 413 | `request_too_large`, `batch_too_large`, `replacement_too_large` | 나눠서 보낸다 |
| 415 | `json_required`, `invalid_encoding` | 헤더를 고친다 |
| 429 | `rate_limited`, `connection_limit`, `busy`, `e2ee_busy` | 기다렸다 다시 |
| 503 | `busy`, `unavailable`, `passkey_unavailable` | 잠시 뒤 같은 요청을 다시. `passkey_unavailable`은 서버 주소 설정 때문에 패스키를 쓸 수 없다는 뜻이다 |

로그인, 가입, 비밀번호 확인은 15분에 아이디당 20번, IP당 100번까지다. `snapshot`, `pull`, `push`, `e2ee-fresh/state` 응답은 `Accept-Encoding: gzip`이면 압축될 수 있다.
