# Portal Wear OS migration experiment

Branch: `experiment/portal-watch-direct-unlock`

This experiment evaluates moving the useful phone-side Portal workflows onto the WristKey Wear OS app, with the Galaxy Watch communicating directly with the Windows host. It must not introduce a mandatory Android-phone relay.

## Findings from Portal-Android

The upstream repository already contains a standalone `:wearApp` module, but it is a companion client rather than a complete replacement for the phone app.

The upstream architecture deliberately keeps secrets on the phone:
- PC credentials, certificates, encryption keys, IP/MAC addresses and network credentials stay on Android.
- The watch receives only device metadata and incoming unlock-request metadata through Google Play Services Wear Data Layer.
- The phone owns the PC transports (Wi-Fi WebSockets and Bluetooth Classic RFCOMM), request coordination and final decision routing.
- The watch UI can show saved device metadata, launch device actions and approve/deny an incoming request. The decision is sent back to the phone.

Therefore, copying `:wearApp` alone does not remove the phone dependency. The phone-owned repositories, credentials, PC transport and unlock coordinator would also need replacement.

## Existing WristKey capabilities

The WristKey Wear OS app already has a more direct architecture for this use case:
- The watch is a BLE GATT peripheral; the Windows service connects to it.
- The watch owns an ECDSA P-256 private key in Android Keystore and signs PC challenges.
- The watch already has optional direct Wi-Fi and Bluetooth RFCOMM link clients.
- The BLE challenge flow already supports explicit on-watch confirmation. A challenge can force a tap with the `FLAG_REQUIRE_TAP` flag; the service displays an approval notification and the watch UI can approve or refuse it.
- The home screen already has an Unlock action that opens `UnlockActivity`.

This means the requested “tap the watch to approve unlock” path is not a blank feature: it exists in the current implementation. The experiment should first verify and harden this path rather than add a second, incompatible unlock protocol.

## Proposed migration strategy

1. Keep the existing WristKey BLE/GATT challenge-response protocol as the only Windows authentication protocol.
2. Use Portal's Wear OS UI and interaction patterns as references: compact saved-PC list, clear incoming request screen, explicit Allow/Deny, request timeout, and immediate dismissal after a decision.
3. Move only portable user-facing workflows to the watch: selecting a paired PC, initiating an unlock, handling an incoming request, viewing connection state, and basic device management.
4. Replace Portal's phone Data Layer gateway with direct WristKey host communication. Do not depend on a phone node, Google Wear Data Layer, or a phone background service.
5. Keep private keys in Android Keystore. Do not copy Windows passwords, Portal phone secrets, or reusable authentication tokens to the watch.
6. Make every approval request single-use and time-bounded. Bind it to the paired host and the exact challenge/request ID; reject duplicates, stale requests, unknown peers and replayed decisions.
7. Do not silently unlock merely because the watch is nearby. Proximity/motion may be a policy signal, but a forced-confirmation request must require an explicit user action.

## Why the Portal phone app cannot simply be moved

Portal's phone app and PC client use Portal-specific contracts and trust provisioning. WristKey's Windows daemon and Credential Provider use a different protocol and device identity model. Copying Portal's phone-side transport or coordinator into WristKey without adapting both ends would produce a watch app that compiles but cannot authenticate to WristKey Windows.

The useful migration target is the workflow and watch UX, not a blind source-tree copy.

## Licensing

Portal-Android is GPL-3.0. This experiment initially uses it as an architectural and UX reference and does not copy Portal source files. If source code is later copied or adapted, preserve copyright/license notices and evaluate the GPL-3.0 obligations for the resulting WristKey distribution before merging or shipping it.

## Acceptance checks

- Watch can pair directly with the WristKey Windows host without an Android phone.
- A PC challenge marked as requiring confirmation opens a watch-visible request.
- Allow signs only the pending challenge once; Deny rejects it; timeout rejects it.
- A decision from a stale or duplicate challenge is ignored.
- The Windows side verifies the signature against the enrolled watch public key and the expected nonce/timestamp.
- The normal automatic proximity path continues to work only under its existing policy.
- The app builds as a Wear OS APK and is tested on Galaxy Watch 4, not only an emulator.

## Implementation status

The first Portal-inspired workflow adaptation is now implemented in WristKey on this experiment branch:

- `UnlockActivity` is now a dedicated Wear OS incoming-request screen with paired-PC identity and explicit Allow/Deny actions.
- The screen is lock-screen visible and requests the display to turn on.
- Touch-zone training is optional; the explicit approval button remains available without prior training.
- Each forced-confirmation challenge receives a random request ID. The activity and notification action buttons return that ID to the service.
- The service ignores stale, replaced and duplicate decisions, and restarts the 10-second timeout for every new challenge.
- The existing WristKey ECDSA challenge-response protocol and direct BLE/Wi-Fi/RFCOMM transports remain unchanged. No phone relay or Wear Data Layer dependency was added.

This is a port of the useful Portal interaction flow, not a verbatim port of Portal's phone application or its GPL-3.0 source. The build and Galaxy Watch 4 end-to-end behavior have not yet been verified.
