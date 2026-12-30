# LiveSync

여러 기기의 Mangayomi Glitch 라이브러리와 읽은 기록을 동기화하는 서버입니다.

## 설치

Docker, Docker Compose, Python 3가 필요합니다. Python 3는 백업 스크립트에 씁니다.

```sh
cp .env.example .env
sed -i "s/^POSTGRES_PASSWORD=.*/POSTGRES_PASSWORD=$(openssl rand -hex 24)/" .env
docker compose up -d
curl --retry 10 --retry-all-errors http://localhost:55441/health
```

기본 설정은 이 컴퓨터에서만 `http://localhost:55441`로 접속합니다. 데이터는 `mangayomi-livesync-data`에 저장됩니다.

인터넷에 공개할 때는 포트를 직접 열지 말고 HTTPS 역방향 프록시를 앞에 두세요. `.env`에서 다음을 바꾸고 `docker compose up -d`를 다시 실행합니다.

- `PUBLIC_URL`: 접속할 `https://` 주소
- `TRUSTED_PROXIES`: 서버 컨테이너에서 보이는 프록시의 IP나 CIDR. 비워 두면 모든 사용자가 같은 IP로 처리됩니다.

프록시는 원래 `Host`와 WebSocket 연결을 전달하고 `X-Forwarded-For`에 클라이언트 IP를 넣어야 합니다. `ALLOW_INSECURE_HTTP`는 `false`로 두세요.

## 첫 관리자

`PUBLIC_URL`에 접속해 가입한 뒤 실행하고, 그 계정의 비밀번호를 입력합니다. 입력한 비밀번호는 화면에 보입니다.

```sh
docker compose exec server /mangayomi-livesync grant-admin 아이디
```

## 백업과 복원

경로는 절대 경로로 적습니다. 백업에는 계정 정보가 들어 있으니 안전한 곳에 보관하세요.

```sh
scripts/backup.sh /절대/경로/livesync.dump
scripts/restore.sh /절대/경로/livesync.dump restore_1
```

복원은 새 DB를 만듭니다. `.env`의 `LIVE_SYNC_DATABASE`를 `restore_1`로 바꾸고 `docker compose up -d`를 실행하면 복원한 DB를 씁니다. 모든 기기에서 다시 로그인해야 합니다.

## 업데이트

먼저 백업하고 새 버전의 소스를 받습니다. `.env`의 `LIVE_SYNC_IMAGE`를 새 버전으로 바꾼 뒤 실행합니다.

```sh
docker compose pull server
docker compose up -d
```

## 개발

이미지는 화면까지 함께 빌드합니다. Node를 따로 설치하지 않아도 됩니다.

```sh
docker build -t livesync .
```

서버만 고칠 때는 `cargo test`를 바로 실행할 수 있습니다. DB 시험은 `TEST_DATABASE_URL`이 있어야 돌아갑니다. `web/dist`가 없으면 화면 자리에 안내문이 들어갑니다. 화면까지 넣으려면 Node 26으로 먼저 빌드합니다.

```sh
cd web
npm ci
npm run check
npm test
npm run build
```

## 문서

- [클라이언트 프로토콜](PROTOCOL.md)
- [Apache-2.0 라이선스](LICENSE). 이미지에 든 구성 요소의 고지는 이미지의 `/licenses`에 있습니다.
