# Sossega

App de bandeja para Windows (Tauri 2) que lembra de beber água e empurra para dormir no horário.

## Água
Meta de 7 garrafas de 500 ml por dia. O dia zera à meia-noite. Entre `wake_time` (08:00) e `water_end` (22:00) o intervalo é dividido em 7; se passar um intervalo sem marcar garrafa, sai uma notificação "Tomou água?", que volta a cada 20 min até você marcar. Para quando bate 7. Dá para marcar pela janela ou pelo menu da bandeja ("Tomei uma garrafa").

## Sono
`sleep_current_target` começa em 01:00 e anda 15 min a cada 3 dias até `sleep_target_final` (00:00).
- 1 h antes: notificação.
- 30 min antes: a tela vai escurecendo (dá para continuar usando o PC por baixo).
- Na hora: tela preta por cima de tudo. Sai digitando "vou dormir agora" (volta em 5 min, até as 05:00) ou adiando 10 min (2 vezes por noite). Nunca desliga o PC.

## Comandos (invoke)
| comando | args | retorna |
|---|---|---|
| get_water / add_bottle / remove_bottle | — | WaterView `{date, count, goal, bottle_ml, total_ml, remaining_ml, bottles[], next_reminder?}` |
| get_settings | — | Settings |
| set_settings | `{settings}` | Settings (erro se HH:MM inválido) |
| get_sleep | — | SleepView `{current_target, final_target, tonight, phase, snoozes_left, snooze_until?, enabled}` |
| get_overlay | — | OverlayState `{phase, opacity, blocking, snoozes_left, phrase, target}` |
| snooze_sleep | — | SleepView ou erro |
| dismiss_sleep | `{phrase}` | SleepView ou erro |
| check_update / install_update, get_autostart / set_autostart `{enabled}`, hide_window, quit | | |

Settings: `{wake_time, water_end, sleep_target_final, sleep_current_target, last_step_date, water_reminders, sleep_enabled, autostart_initialized}`.

Eventos: `water-changed` (WaterView), `water-reminder` (contagem), `overlay` (OverlayState), `sleep-changed` (SleepView), `check-update`.

Dados: `state.json` em `%APPDATA%\com.pedronly.sossega`.

## Pendências
- `plugins.updater.pubkey` em `src-tauri/tauri.conf.json` está como TODO: gere com `npx tauri signer generate` e configure a chave privada no build de release.
- Ícones copiados do Anti TDAH, trocar pelos do Sossega.
- `src/index.html` e `src/overlay.html` são telas provisórias para testar o back-end.
- A sobreposição cobre só o monitor principal.
