## Install or upgrade

| Platform | Download |
| --- | --- |
| Linux x86-64 (Intel and AMD) | [kairo-linux-amd64](https://github.com/${GITHUB_REPOSITORY}/releases/download/${GITHUB_REF_NAME}/kairo-linux-amd64) |
| Linux ARM64 (AArch64) | [kairo-linux-arm64](https://github.com/${GITHUB_REPOSITORY}/releases/download/${GITHUB_REF_NAME}/kairo-linux-arm64) |
| SHA-256 checksums | [SHA256SUMS](https://github.com/${GITHUB_REPOSITORY}/releases/download/${GITHUB_REF_NAME}/SHA256SUMS) |

Download the binary for your machine and `SHA256SUMS` into the same directory. The binaries target GNU/Linux with glibc. For x86-64, run the following commands. On ARM64, replace `amd64` with `arm64`.

```sh
sha256sum --check --ignore-missing SHA256SUMS
chmod +x kairo-linux-amd64
./kairo-linux-amd64 ./config.toml
```

**Docker** supports `linux/amd64` and `linux/arm64`. Pin the version for repeatable deployments and mount your configuration at `/app/config.toml`.

```sh
docker pull ghcr.io/${IMAGE}:${VERSION}
```

Keep your existing configuration and compare it with the [${GITHUB_REF_NAME} example](https://github.com/${GITHUB_REPOSITORY}/blob/${GITHUB_REF_NAME}/config.toml). For a new installation, change the example password before starting the server. After restarting, check `GET /version` for `${VERSION}`.
