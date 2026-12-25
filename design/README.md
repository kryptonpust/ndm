# NDM design

Everything about how NDM looks and behaves for people.

| Folder | What | Source of truth |
|---|---|---|
| `tokens/tokens.json` | Colours (light + dark), type, spacing, radii, shadow — one entry per token with a usage note | Edited on the NDM Design System page and copied here, or edited here and published back. Keep both in step |
| `flows/` | One file per user flow, as Mermaid diagrams + notes on each step | Here |
| `screens/` | One spec per screen: purpose, the `ndm-view` data each element shows, states, platform differences, accessibility | Here |
| `research/` | Interview notes and usability test results (no personal data: use participant codes) | Here |
| `assets/logo/` | NDM mark (an N in three parts), lowercase "ndm" wordmark, lockups (light + on-dark) and app icon as SVG | Here; uploaded to the design system's Logos group |

## How tokens reach the apps

```
design/tokens/tokens.json ──► tools/gen-theme (M1) ──► crates/ndm-desktop/src/theme.rs   (GPUI)
                                                  └──► apps/android/.../ui/theme/Tokens.kt (Compose)
```

The generator is a small Rust binary built in M1. Until then, apps read nothing from here.

## Rules

- Every screen spec names the `ndm-view` fields it shows and covers empty, loading, error, offline-device and long-text states.
- State is never shown by colour alone (see the design system README).
- Copy follows the voice rules in the design system README: name things the way people see them, say what happens, give the reason and the fix.
