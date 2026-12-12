# Building ZenLocal

You need Node.js 20+, Rust and the Tauri prerequisites for Windows.

```
npm install
npm run fetch-stack
npm run tauri dev
```

`fetch-stack` downloads the versions pinned in `stack.json` from the
official sites, checks their SHA-256 and unpacks them into `stack\`.

## Tests

```
cd src-tauri
cargo test
```

The ignored tests start the real servers from `stack\`, and some download
other PHP, MariaDB and Node.js versions or WordPress and Laravel:

```
cargo test -- --ignored
```

## Third-party notices

`THIRD-PARTY-NOTICES.txt` is written by `npm run notices` from `stack.json`,
the Rust crates and the npm packages that go into the app. A new program in
`stack.json` needs an entry in `scripts/notices.mjs` first.

## Releasing

Bump the version in `package.json` and `src-tauri/Cargo.toml`, add a section
for it to `CHANGELOG.md`, then:

```
npm run release
npm run release publish
```

The first builds a signed installer and `latest.json` into `release\<version>\`,
the second uploads that folder as a GitHub release. ZenLocal checks
`releases/latest/download/latest.json` on start and offers the update.

The signing key is `%USERPROFILE%\.tauri\zenlocal.key`, or
`TAURI_SIGNING_PRIVATE_KEY`. The build stops if the key doesn't match the
public key in `tauri.conf.json`, or if the notices are out of date.

MariaDB and phpMyAdmin are GPL-2.0, so the release also carries their source:
the archives named under `source` in `stack.json` are downloaded, checked and
uploaded with the installer. When one of them changes version, take the new
archive's SHA-256 from the project's own checksum list.
