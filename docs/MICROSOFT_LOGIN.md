# Microsoft login setup

`sb-client join` signs in with a Microsoft account using the **device-code
flow**: it prints a short code, you enter it at Microsoft's own page in your
browser, and the client never sees your password.

To do that it needs an **Azure app (client ID)** that **Mojang has approved**
for the Minecraft services. Without approval, `api.minecraftservices.com`
answers `403 Invalid app registration`, and the client says
"Mojang has not approved the client ID".

## 1. Register an Azure app

1. Sign in at the Azure portal with your Microsoft account and open
   **App registrations → New registration**
   ([Microsoft's guide](https://learn.microsoft.com/en-us/entra/identity-platform/quickstart-register-app)).
2. **Supported account types:** one that includes **personal Microsoft
   accounts**. Sign-in goes through the `consumers` endpoint, which only
   accepts personal accounts.
3. **Redirect URI:** none needed for the device-code flow.
4. After creating it, under **Authentication**, set **Allow public client
   flows** to **Yes**. The device-code flow is a public-client flow.
   (Not confirmed by Mojang's docs; it is Microsoft's requirement for device
   code.)
5. No client secret is needed. Copy the **Application (client) ID** and the
   **Directory (tenant) ID**.

## 2. Apply to Mojang

Submit the app at **<https://aka.ms/mce-reviewappid>**. Community
documentation says it asks you to accept the EULA, and for your email, the
application name, the client ID and the tenant ID. Mojang reviews requests by
hand and adds approved apps to an allow list. No review time is published.

## 3. Use it

SkyblockClient's own app (`HySkyblockClient`, client ID
`da29f4de-63ea-4243-9acd-84358a6a8563`) is built in. A fork must register its
own app and set it at run time:

```bash
export SKYBLOCK_MSA_CLIENT_ID=<your client ID>
```

```bash
cargo run --profile fast -p sb-client -- join <server address> 30
```

The client ID is not a secret; it can be committed or built in later. The
tokens the sign-in produces are secrets: they stay in memory and are never
logged or written to disk.

## Error messages

| Message | Meaning |
|---|---|
| Mojang has not approved the client ID | Step 2 is still pending |
| Microsoft refused this app registration | Wrong client ID, or public client flows are off |
| This is a child account | The account must be added to a Microsoft family |
| This account has no Xbox profile yet | Sign in once at xbox.com |
| This account doesn't own Minecraft: Java Edition | Ownership check failed |
