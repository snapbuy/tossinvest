TOSS 증권 API를 사용해서 시장 모니터링 및 전략매매를 Rust로 구현

## Docker로 실행

```bash
cp .env.example .env            # TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 입력 (git·이미지에 안 들어감)
docker compose build
docker compose run --rm toss 005930 AAPL         # 실시간 시세
docker compose run --rm toss watch add 005930    # 관심종목은 toss-data 볼륨(/data/watchlist)에 저장
docker compose run --rm toss watch               # 관심종목 실시간
docker compose run --rm toss sml 005930 AAPL     # 증권시장선
docker compose run --rm --entrypoint toss-order toss list
```

compose 없이:

```bash
docker build -t toss-ticker .
docker run --rm -it --env-file .env -v toss-data:/data toss-ticker watch
```

- 자격증명은 이미지에 굽지 말고 `--env-file`(또는 `-e`)로 넘깁니다. 파일로 넘기려면
  `-v ~/.config/toss/credentials:/run/secrets/toss:ro -e TOSS_CREDENTIALS_FILE=/run/secrets/toss`
  (Linux 호스트에선 컨테이너 사용자(uid 10001)가 읽을 수 있어야 합니다).
- 화면을 갱신하는 모드(시세, `watch`, `sml`, `chart`)와 `toss-order`의 `y` 확인은 TTY가 필요하므로 `-it`를 붙이세요.
- Apple Silicon Mac에서도 그대로 빌드됩니다(arm64 이미지). x86 서버용은 `docker buildx build --platform linux/amd64 -t toss-ticker .`
