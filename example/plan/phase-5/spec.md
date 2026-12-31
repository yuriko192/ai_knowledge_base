# Phase 5 Specification — Auth, Request Signing & Vault Encryption

> **Source design**: [`notes.md`](../notes.md) (Section 4, and Section 10 — *Phase 5: Auth, Request Signing & Vault Encryption*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md) to [`phase-4/spec.md`](../phase-4/spec.md)
> **Status**: Implemented.

---

## 1. Objective & Scope

Today, everyone who can reach the server can read and change everything in the Web UI. Phase 5 adds one password for the Web UI, signs every API request in the browser, and encrypts the Confluence credentials that Phase 9 needs.

### 1.1 In Scope
- **Setup, login, logout, Lock Vault and Change Password** (sections 2 and 3).
- **The vault**: a random key that encrypts secrets, protected by the password (section 2).
- **Signed requests**: every `/api/*` request needs a session and a signature from the browser (sections 4 and 5).
- **Protected pages and files**: HTML pages and `_assets/` files need a session (section 4.4).
- **Confluence profiles** in a new settings page (section 6).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| HTTPS | The app serves HTTP. Use a reverse proxy or an SSH tunnel if the network is not trusted (section 1.4). |
| Authentication for `/mcp` | The notes keep it open (section 7.2). It arrives in Phase 7. |
| Testing the Confluence credentials | Needs an HTTP client, which arrives in Phase 9. |
| Encrypting documents, history or drafts | The `.md` files stay readable on disk for other programs. |
| Encrypted snapshots and merge tokens | Phase 9. They use the same vault. |
| Several users, a list of sessions, password recovery | Single-user app. Section 2.5 describes a forgotten password. |

### 1.3 Decisions the Notes Leave Open or That Change Them
| Question | Decision |
| --- | --- |
| Who may set the first password? | The first visitor (section 2.4). Until then, anyone who can reach the server can do it. |
| Do sessions survive a server restart? | No. They exist only in memory. The vault needs a login after a restart anyway, so nothing about sessions is stored on disk, not even encrypted. |
| Is `Sec-Fetch-Site` required? | No. Browsers do not send it to `http://<LAN IP>`. It is checked if it is present, and `Origin` is checked too (section 4.3). |
| `GET /api/auth/session-key`? | `POST`, because a browser always sends `Origin` with it. |
| Sign in `htmx:configRequest`? | No, in `htmx:beforeSend`. The final address and body do not exist earlier (section 5.3). |
| How is the body signed? | Its hash is sent as a header and is part of the signature. The server can then reject a request before it reads the body. |
| Always `403`? | `401` without a valid session, `403` for a wrong signature. The browser has to react differently. |
| Which AEAD? | XChaCha20-Poly1305 everywhere. Its 24-byte nonce can be random without a counter. |

### 1.4 What This Protects, and What It Does Not
| Threat | Result |
| --- | --- |
| Someone in the network opens the Web UI or calls `/api/*` with `curl` | Rejected |
| A script or agent has a copied session cookie | `/api/*` is rejected. **HTML pages can still be read**, because a browser cannot sign the opening of a page. |
| A request is recorded and sent again | Rejected |
| Another website sends requests from the user's browser | Rejected |
| Someone reads `config.yaml` | The credentials are encrypted. A weak password can be guessed offline, so it needs at least 12 characters. |
| Someone changes `base_url` in `config.yaml` to receive the token | The credentials no longer decrypt (section 6.2) |
| **Someone else in the network opens the app before the password is set** | **Not protected.** They can choose the password. Section 2.5 describes how to undo it. |
| **Someone records the network traffic** | **Not protected.** The password and all pages are sent in plain HTTP. |
| **A program with access to the files or to the browser profile of the user** | **Not protected.** It can change documents directly or use the browser. |

---

## 2. Password and Vault

### 2.1 Keys
```text
password ──Argon2id + salt──► KEK ──decrypts──► vault key ──encrypts──► Confluence credentials
```

- The **vault key** has 256 random bits and is created at setup. It never changes, so a new password does not require encrypting anything else again.
- The password and the KEK are erased (`zeroize`) after use. The vault key is held in memory while the vault is unlocked.
- There is no separate password hash. The password is correct if it decrypts the vault key.

### 2.2 Format
The `auth` block has the form that Phase 1 already reads and keeps:

| Field | Value |
| --- | --- |
| `kdf` | `argon2id` (version 1.3) |
| `kdf_salt_b64` | 16 random bytes |
| `kdf_params` | `m_cost_kib: 65536, t_cost: 3, p_cost: 1` |
| `vault_key_enc` | `enc:v1:<nonce>:<ciphertext>` |

- Every encrypted value uses `enc:v1:`, with nonce and ciphertext in Base64 and a new random nonce for each encryption.
- The additional authenticated data (AAD) names the place of a value, so it cannot be moved to another place: `ai_knowledge:v1:vault_key` for the vault key, and section 6.2 for credentials. The parts of an AAD are joined with a line break.
- **An invalid `auth` block is an error and never means "no password".** Unknown `kdf`, a value that cannot be decoded, or parameters outside 19,456 to 1,048,576 KiB, 1 to 10 passes and 1 to 4 lanes make the login fail with the exact reason. The server still starts.

### 2.3 Writing `config.yaml`
This is the first phase in which the app changes the root `config.yaml` of the user. `save_root_config` would remove all comments and every setting that this version does not know, such as `ui` from the notes.

Instead, only the top-level block `auth:` or `confluence:` is replaced in the text. As in `write_project_id`, the result is parsed before it is written. If the block does not have the new values, or another setting changed, nothing is written and the user sees an error. Comments inside the replaced block are lost.

- The change is made under `recovery_lock`, based on the file as it is now and not on the settings in memory. An invalid file is not changed.
- The settings in memory are updated under the same lock. The file watcher then finds nothing new in `auth`.
- The file gets the permission `0600` on Unix.

### 2.4 Setup
While `config.yaml` has no `auth` block, every page redirects to `/setup`, and `/api/*` returns `401`. This also applies to existing installations after the update.

- The server logs a warning at the start: `No password is set. Open http://<address>/setup and choose one. Until then, anyone who can reach this server can do it.`
- The page asks for the password twice. The minimum is 12 characters, the maximum 1,024 bytes. There are no rules about character types.
- After success, the browser is logged in. If two browsers send the form at the same time, the first one wins, and the second one gets `409`.

### 2.5 Forgotten Password
The password cannot be recovered. `/login` links to this explanation: stop the server, remove the `auth` block from `config.yaml`, start it again and choose a new password. Documents, history and drafts are not affected. The Confluence credentials have to be entered again.

### 2.6 Changes to `auth` From Outside
If a reload of `config.yaml` finds an `auth` block that differs from the one in memory, the vault is locked and all sessions end. If the block is gone, the app returns to setup and logs the warning from section 2.4 again. An invalid `config.yaml` changes nothing, as in the Phase 4 spec, section 3.4.

---

## 3. Sessions

### 3.1 States
A session exists only while the vault is unlocked. Two states are therefore enough:

| State | Web UI | Vault key | Files, watcher, later `/mcp` |
| --- | --- | --- | --- |
| **Locked**: after the start, after Lock Vault | Only `/login` | Not in memory | Work normally |
| **Unlocked**: after the first login | Works in every browser that is logged in | In memory | Work normally |

| Action | Sessions | Vault |
| --- | --- | --- |
| Login | A new one. The old one of the same browser ends. | Unlocked |
| Logout | This one ends | **Stays unlocked**, so that Phase 9 can continue to check Confluence |
| Lock Vault | All end | Locked, key erased |
| Change Password | All others end | Stays unlocked, wrapped with the new password and a new salt |
| Server restart | All end | Locked |

Sessions do not expire by themselves. Open streams (`/api/events` and drafts) end together with their session. For this, the middleware ends the response body when the session ends, so the handlers do not change.

### 3.2 What a Session Contains
- **Cookie**: 32 random bytes, `HttpOnly; SameSite=Strict; Path=/; Max-Age=34560000` (400 days, the maximum in Chrome). `Secure` is added if `Origin` starts with `https://`. The server keeps only a SHA-256 hash of it.
- **Cookie name**: `ak_session_<port>`. Browsers do not separate cookies by port, so two servers on one computer would otherwise log each other out.
- **`public_key`** of the browser, and a random **`key_id`**.
- **`wrap_key`**: 32 random bytes that decrypt the private key stored in the browser.

### 3.3 Limits for Guessing
- After 5 wrong passwords from one IP address, it has to wait 1 second, then twice as long after each further failure, up to 5 minutes. The response is `429` with `Retry-After`. A success or one hour without a failure resets the counter.
- The limit is per address, so that another device cannot lock out the user. Behind a reverse proxy, all devices share one limit, because `X-Forwarded-For` can be forged.
- One address can have only one attempt running, and Argon2id runs only once at a time outside the threads that serve requests. Many attempts can therefore not use up the memory.
- **Change Password** uses the same limit for the current password.

---

## 4. Requests

### 4.1 Routes
| Route | Needs | Purpose |
| --- | --- | --- |
| `GET /health`, `GET /static/*` | Nothing | `/health` no longer returns `data_dir` |
| `GET /setup`, `GET /login` | Nothing | Pages without any project data |
| `POST /api/auth/setup` | No password exists yet | `{ password, public_key }` |
| `POST /api/auth/login` | Password | `{ password, public_key }` |
| `POST /api/auth/session-key` | Cookie | Returns `{ key_id, wrap_key, server_time }` |
| `POST /api/auth/logout`, `POST /api/auth/lock` | Signature | Ends one or all sessions |
| `PUT /api/auth/password` | Signature | `{ current_password, new_password }` |
| `/api/settings/confluence/profiles...` | Signature | Section 6 |
| **Every other `/api/*` route** | Signature | |
| Pages and `/projects/{id}/assets/*` | Cookie | Section 4.4 |

- Setup and login return the same fields as `session-key` and set the cookie.
- Responses under `/api/auth/*` have `Cache-Control: no-store`.
- **New routes are protected by default.** The middleware wraps the whole `/api` router, including unknown addresses, and the three routes without a signature are added outside it.

### 4.2 Signature
| Header | Content |
| --- | --- |
| `X-Key-Id` | `key_id` of the session |
| `X-Timestamp` | Unix time in milliseconds |
| `X-Nonce` | 16 random bytes, Base64 |
| `X-Content-SHA256` | SHA-256 of the body in hex, also for an empty body |
| `X-Signature` | Ed25519 signature, Base64 |

The signed text has six lines, joined with `\n`:

```text
ak-v1
<METHOD>
<path and query, exactly as sent>
<X-Timestamp>
<X-Nonce>
<X-Content-SHA256>
```

The server must use `OriginalUri`, because `axum` removes `/api` from the path inside a nested router. It must not decode or normalize the address.

### 4.3 Checks
In this order, before any handler runs:

1. **Origin**: if `Origin` is present, its host and port must equal `Host`. For every method except `GET` and `HEAD`, it must be present. If `Sec-Fetch-Site` is present, it must be `same-origin`. This step also applies to setup, login and `session-key`.
2. **Session**: the cookie belongs to a session, otherwise `401`. `X-Key-Id` belongs to the same session, otherwise `403`.
3. **Time**: at most 30 seconds before or after the time of the server.
4. **Signature**: `verify_strict` with the public key of the session.
5. **Nonce**: not used in this session before. It is stored for 60 seconds, which covers the complete time window. Only nonces with a valid signature are stored, so others cannot fill the memory.
6. **Body**: read it up to the limit, compare its hash, and pass it to the handler.

- The body limit in step 6 is 50 MB plus 1 MB for the form data around a file. An upload is now held in memory until its hash is checked. Nothing is written to `_assets/` before that.
- A reverse proxy must keep the `Host` header.

| Status | Code | When |
| --- | --- | --- |
| `401` | `LOGIN_REQUIRED` | No valid session, or the vault is locked |
| `401` | `WRONG_PASSWORD` | Login, or the current password in Change Password |
| `403` | `INVALID_SIGNATURE` | Header missing, wrong origin, key, signature or body hash, or repeated nonce |
| `403` | `CLOCK_SKEW` | Outside the 30 seconds. `details.server_time` has the time of the server. |
| `409` | `ALREADY_EXISTS` | Setup when a password exists |
| `409` | `SETUP_REQUIRED` | Login when no password exists |
| `409` | `PROFILE_IN_USE` | Section 6.1 |
| `429` | `TOO_MANY_ATTEMPTS` | Section 3.3 |

### 4.4 Pages and Files
- **Pages** without a session redirect with `303` to `/login?next=<path and query>`. `next` is accepted only if it starts with one `/` that is not followed by `/` or `\`, so a link cannot lead to another website.
- **Files** without a session return `401`.
- **Caching**: pages have `Cache-Control: no-store`, so the back button shows nothing after a logout. Files have `private, no-cache`.
- **Links from other apps**: with `SameSite=Strict`, a browser sends no cookie when a link in Slack opens a page, and the user lands on `/login` despite being logged in. `/login` therefore first calls `session-key`. That request comes from the app itself and has the cookie. If the stored key can be decrypted, the browser continues to `next` without a password.
- **Content Security Policy** for pages:

```text
default-src 'self'; script-src 'self' 'sha256-<inline script>'; style-src 'self' 'unsafe-inline';
img-src * data:; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'
```

A script that runs in a page can use the signing key, so a script inside a document would defeat this whole phase. The renderer already escapes raw HTML, and the policy is the second barrier. The hash is computed from the inline script in `layout.rs` and not copied by hand. The policy for files from the Phase 3 spec stays.

---

## 5. Browser

### 5.1 Key
WebCrypto (`crypto.subtle`) does not exist on `http://<LAN IP>`, so the `@noble` packages are used. `crypto.getRandomValues` and IndexedDB work there.

1. At login, the browser creates an Ed25519 key pair and sends the public key with the password.
2. It encrypts the private key with `wrap_key` (XChaCha20-Poly1305, AAD `key_id`) and stores `{ key_id, nonce, ciphertext }` in IndexedDB.
3. **Every page load** starts with an empty memory, so it calls `session-key` once and decrypts the key. Requests wait for this.

If IndexedDB is not available, for example in some private windows, the login page says so and does not log in.

### 5.2 `signedFetch`
New module `frontend/src/auth/`. `signedFetch(url, init)` replaces `fetch` in all four places that call `/api/*`: `editor/api.ts`, `stream.ts`, `pages/editor.ts` (preview) and `saveOrder` in `app.ts`.

- **Uploads**: the bytes of a `FormData` are not known before it is sent. `new Response(formData)` returns the finished bytes and the `Content-Type` with its boundary. These bytes are hashed and sent.
- **Time**: the browser remembers the difference to `server_time` and corrects its timestamps. A device with a wrong clock therefore works. After `CLOCK_SKEW`, it corrects the difference and tries once more.
- **`INVALID_SIGNATURE` or `LOGIN_REQUIRED`**: another tab may have logged in again. The key is loaded again, and the request is sent once more. If that fails too, the login dialog opens (section 5.4).
- Each attempt has a new nonce and timestamp.

### 5.3 HTMX
In `htmx:configRequest`, the parameters are not yet encoded, and those of a `DELETE` are not yet part of the address. In htmx 2.0.11, `htmx:beforeSend` runs after `xhr.open` and directly before `xhr.send(body)`. At this point, the address (`pathInfo.finalRequestPath`) is final and headers can still be set.

The handler replaces `send` on this one `xhr`. The new function gets the final body, waits for the key, sets the five headers and calls the original `send`. It does nothing if the request was aborted while waiting.

An `xhr` cannot be sent twice. After `401`, the login dialog opens, and the user clicks the button again after the login. The form keeps its values.

### 5.4 Login Dialog
When a session ends, open pages may contain unsaved text. They must not be redirected. The login dialog appears above the page and asks for the password. After the login, the page continues.

- All requests of a page share one dialog. Waiting `signedFetch` requests are sent after the login.
- The dialog can be closed, so that text can be copied. Requests then fail with `LOGIN_REQUIRED`, and a bar shows `You are logged out.` **Log In**.
- **Editor**: `connection.ts` treats most `4xx` errors as final and stops saving. `401` and `403` with `CLOCK_SKEW` must count as temporary, like `408`. The status is `Not saved. Log in to continue.` After the login, all unsent changes are sent.
- **Live pages**: `live.ts` loads its own address again and would get the login page. It uses `redirect: "manual"` and opens the dialog if the response is a redirect.
- If the server has no password anymore, the dialog links to `/setup`.
- After **Logout** or **Lock Vault**, the browser deletes the key from memory and IndexedDB and opens `/login`. Other open tabs show the dialog. Their content stays visible behind it until they are closed or reloaded.
- Before **Logout** and **Lock Vault**, an editor in the same tab sends its last changes.

### 5.5 Pages
- `/setup` and `/login`: a small page without sidebar. The fields have `autocomplete="new-password"` and `"current-password"` for password managers. While waiting after `429`, the button shows the remaining seconds.
- **Top bar**: a menu with **Settings**, **Lock Vault** and **Log Out**. Lock Vault asks first: `All browsers are logged out, and Confluence sync stops until the next login.`
- `/settings`: **Change Password** and **Confluence Profiles**.

---

## 6. Confluence Profiles

### 6.1 Settings
| Route | Purpose |
| --- | --- |
| `GET /api/settings/confluence/profiles` | Name, `base_url`, email and `credentials`: `saved`, `missing` or `unreadable`. **Never the token.** |
| `PUT /api/settings/confluence/profiles/{name}` | Create or change: `{ base_url, email, api_token }` |
| `DELETE /api/settings/confluence/profiles/{name}` | Delete |

- **Name**: letters, digits, spaces, `-` and `_`, at most 64 characters. Spaces at the start and the end are removed. Renaming a profile also changes the projects, linked pages and frontmatter that refer to it. A document with a draft keeps the old name in its frontmatter.
- **`base_url`** must start with `https://`, because the token is sent to it. Profiles written by hand with `http://` still load but are marked in the settings.
- An empty `api_token` keeps the saved one, but only if `base_url` stays the same.
- A profile that a project uses cannot be deleted. The error `PROFILE_IN_USE` names the projects.
- After a change, the watcher sees the new `config.yaml` and scans everything, which also updates warnings about unknown profiles.

### 6.2 Encryption
`email_enc` and `api_token_enc` are encrypted with the vault key. The AAD contains `ai_knowledge:v1:confluence`, the profile name, `base_url` and the field name.

**Why `base_url` is included**: otherwise, a program that can write `config.yaml` could change the address, and the app would send the token there. Now the credentials become `unreadable`, and the user has to enter them again. This also happens if the user changes `base_url` by hand.

---

## 7. Effects on Other Phases

### 7.1 Existing Clients and Tests
- Scripts that call `/api/*` directly stop working. This is intended. Agents use `/mcp` from Phase 7 on.
- The tests in `server.rs` send unsigned requests. `TestServer` gets a session and signs in `send`, so that the existing tests stay the same.
- `make dev` restarts the server after every Rust change, which now requires a new login each time.

### 7.2 Later Phases
- **Phase 7**: `/mcp` needs no password. Everyone who can reach the server can then read and change documents through it, and the password protects only the Web UI and Confluence. The Phase 7 spec should decide whether `/mcp` accepts only local connections by default.
- **Phase 9**: gets the vault through the engine and uses `encrypt(aad, bytes)` and `decrypt(aad, text)`. It has to handle `VaultLocked`. The key for `token_mac` must be derived from the vault key, not be the vault key itself.

---

## 8. Modules and Dependencies

| Path | Change |
| --- | --- |
| `src/auth/vault.rs` | New: Argon2id, vault key, `encrypt` and `decrypt`, lock state. Owned by the engine. |
| `src/auth/session.rs` | New: sessions, nonces |
| `src/auth/limiter.rs` | New: section 3.3 |
| `src/config/config.rs` | Replacing one block (section 2.3) |
| `src/engine/live.rs`, `src/engine.rs` | Changes to `auth` in `reload_root_config` and `refresh_all` |
| `src/server/auth_api.rs`, `src/server/settings_api.rs` | New: routes from sections 4.1 and 6.1 |
| `src/server/guard.rs` | New: middleware for pages and `/api/*` |
| `src/server/server.rs` | Routers, warning without a password, client address (`into_make_service_with_connect_info`) |
| `src/server/views/` | New: setup, login, settings. Changed: top bar and login dialog in `layout.rs` |
| `src/error.rs` | New codes from section 4.3, and `VaultLocked` |
| `frontend/src/auth/` | New: key, `signedFetch`, HTMX, dialog |
| `frontend/src/pages/{login,settings}.ts` | New. `login.ts` also serves `/setup`. |

Newest versions on 2026-12-28. **Installing them needs the approval of the user.**

| Package | Version | Use |
| --- | --- | --- |
| `argon2` | 0.6 | KEK |
| `chacha20poly1305` | 0.11 | Encryption |
| `ed25519-dalek` | 3.0 | Signatures |
| `sha2` | 0.11 | Body hash, cookie hash. Already in `Cargo.lock` through other crates. |
| `getrandom` | 0.4 | Random bytes. Already in `Cargo.lock`. |
| `base64` | 0.22 | Already in `Cargo.lock`. 0.23 would add a second copy. |
| `zeroize` | 1.9 | Erasing keys |
| `@noble/curves`, `@noble/ciphers`, `@noble/hashes` | 2.5 | The same in the browser |

- **Not needed yet**: `hmac` (Phase 9).
- **Database**: no migration.

---

## 9. Implementation Order

Steps 1 to 3 change nothing visible. Step 4 has to be complete before the app is usable again. Commit only when the user asks, not after each step.

1. **Dependencies**, after approval. Then measure two values that this spec does not know yet: the time of one login with the parameters from section 2.2 (target: below one second on the user's computer), and the time to hash a 50 MB file in the browser. If hashing blocks the page noticeably, move it to a Web Worker.
2. **Vault and `config.yaml`** (sections 2.1 to 2.3).
3. **Sessions, limits and middleware** (sections 3 and 4), without connecting them to the router.
4. **Protection**: setup and login pages, `frontend/src/auth/`, middleware in the router, `TestServer`.
5. **Login dialog, editor and live pages** (section 5.4).
6. **Settings**: Change Password, Lock Vault, Confluence profiles, changes to `auth` from outside.
7. **Update documents**: status in `README.md` and in this file, and the comment in `example/config.yaml.template`. `notes.md` is already updated.

---

## 10. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, new unit tests are added only on request. Check the browser parts through `http://<LAN IP>` and not only through `localhost`, because browsers behave differently there.

1. **Setup and login**
   - A new and an existing data directory both open `/setup`, and the log has the warning. After setup, `/setup` cannot be used again.
   - Closing and opening the browser needs no password. A server restart needs one.
   - The sixth wrong password in a row returns `429` with `Retry-After`. A login from another device still works.
   - A link to a document from another website opens the document without a password while logged in.
   - `/login?next=//example.com` and `/login?next=/\example.com` do not leave the app.
2. **Signatures**
   - `curl` without a cookie gets `401` from every `/api/*` route, and with only the cookie `403`. Check the complete list of routes, not a sample.
   - A recorded request that is sent again gets `403`. So does a request with a changed method, query, body or timestamp.
   - Creating, renaming, moving, deleting, dragging, uploading a file of 50 MB, previewing and both streams work.
   - Addresses with spaces, umlauts and `|` in the path or query work.
   - A device whose clock is 10 minutes wrong works.
   - Setup, login and `session-key` with a foreign `Origin` get `403`.
3. **Pages**
   - Without a session, no page and no file from `_assets/` can be opened. The back button after a logout shows no content.
   - The browser console shows no violation of the Content Security Policy on any page.
4. **End of a session**
   - Lock Vault ends all sessions and open streams within a second. Outside changes are still recorded.
   - Restarting the server while typing in the editor shows the dialog. After the login, the draft contains everything that was typed, also what was typed while the server was down.
   - Logging in again in one tab does not disturb another tab.
   - Change Password keeps this browser logged in and logs out all others. The old password no longer works, and the Confluence credentials are still readable.
   - Two servers on different ports of one computer do not log each other out.
5. **Vault and `config.yaml`**
   - Setup and saving a profile keep comments and unknown settings outside the changed block.
   - `config.yaml`, `global.db`, all `knowledge.db` files and the log contain neither password, token nor email in plain text.
   - Changing one character of `vault_key_enc`, or using invalid `kdf_params`, makes the login fail with a clear message. The app does not offer setup.
   - Removing the `auth` block while the server runs ends all sessions and opens `/setup` again.
   - Changing `base_url` by hand, or copying `api_token_enc` to another profile, shows the credentials as unreadable.
6. **Profiles**
   - A profile can be created, changed and deleted. No response contains the token.
   - Deleting a profile that a project uses is refused with the name of the project.
7. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck`, `pnpm test` and `pnpm build` pass.
