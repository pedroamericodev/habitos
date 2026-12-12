# Hábitos

App de bandeja para Windows (Tauri 2) que lembra de beber água e empurra para dormir no horário. Tema escuro, janela de 340x560.

## Telas
- **Água** (janela principal, abre clicando no ícone da bandeja): contagem do dia, as garrafas (clique para marcar/desmarcar), botão "Tomei uma garrafa", lista de hoje com o horário de cada garrafa, próximo lembrete e horário de dormir.
- **Histórico** (ícone de calendário): esta semana e este mês (tomado, faltando, dias na meta) e os últimos 14 dias.
- **Configurações** (ícone de ajustes): tudo é salvo na hora.
- **Hora de dormir**: janela separada que aparece sozinha no horário.

## Água
Meta: `bottles_goal` garrafas (padrão 7, de 1 a 12) de `bottle_ml` ml (padrão 500, de 100 a 2000). O dia zera à meia-noite. Entre `wake_time` (08:00) e `water_end` (22:00) o intervalo é dividido pela meta; se passar um intervalo sem marcar garrafa, sai uma notificação "Tomou água?", que volta a cada 20 min até você marcar. Para quando bate a meta. Dá para marcar pela janela ou pelo menu da bandeja.

### Histórico
Cada dia fica guardado para sempre em `state.json` (`history`): `{ml, goal_ml}`, com a meta daquele dia congelada (mudar a meta depois não reescreve o passado). O registro de hoje é atualizado a cada garrafa e fechado na virada do dia. Semana = segunda até hoje; mês = dia 1 até hoje. Dias em que o app não rodou contam com a meta atual e 0 ml (viram "faltando").

## Sono
- `sleep_current_target` ("Dormir às", qualquer horário: 22:00, 23:30, 00:00, 01:00…) anda `step_minutes` (15) a cada `step_every_days` (3) dias até `sleep_target_final` ("Meta final").
- A partir de `alerts_start_minutes` (90) antes: avisos leves a cada `alerts_interval_minutes` (30).
- `serious_alert_minutes` (15) antes: aviso sério ("Se prepara pra dormir. Não começa mais nenhum jogo nem nada novo.").
- Na hora: abre a janela de dormir (340x560, centralizada no monitor principal, sempre por cima, fora da barra de tarefas, não fecha no X/Alt+F4). Sai digitando "vou dormir agora" (volta a cada 5 min até as 05:00) ou adiando 10 min (2 vezes por noite). Nunca desliga o PC.
- Cada aviso sai uma vez por noite. Se o app abrir no meio da janela de avisos, sai só o aviso do intervalo atual.

Fases: `idle | gentle | serious | block | paused`.

## Comandos (invoke)
| comando | args | retorna |
|---|---|---|
| get_water / add_bottle / remove_bottle | — | WaterView `{date, count, goal, bottle_ml, total_ml, remaining_ml, bottles[], next_reminder?}` |
| get_water_stats | — | `{week:{ml, goal_ml, days_hit, days}, month:{…}, debt_ml_week, debt_ml_month, days:[{date, ml, goal_ml}]}` (31 dias, mais recente primeiro) |
| get_settings | — | Settings |
| set_settings | `{settings}` | Settings (erro em português se algum campo for inválido) |
| get_sleep | — | SleepView `{current_target, final_target, tonight, phase, snoozes_left, snooze_until?, enabled}` |
| get_sleep_screen | — | SleepScreen `{phase, blocking, snoozes_left, phrase, target}` |
| snooze_sleep | — | SleepView ou erro |
| dismiss_sleep | `{phrase}` | SleepView ou erro |
| check_update / install_update, get_autostart / set_autostart `{enabled}`, hide_window, quit | | |

Settings: `wake_time, water_end, bottles_goal, bottle_ml, sleep_current_target, sleep_target_final, step_minutes (1–120), step_every_days (1–30), alerts_start_minutes (5–720), alerts_interval_minutes (5–240), serious_alert_minutes (menor que alerts_start_minutes), last_step_date, water_reminders, sleep_enabled, autostart_initialized`.

Eventos: `water-changed` (WaterView), `water-reminder` (contagem), `sleep-screen` (SleepScreen), `sleep-changed` (SleepView), `check-update`.

Dados: `state.json` em `%APPDATA%\com.pedronly.habitos`.

## Desenvolvimento
```
npm install
npm run dev     # roda o app
npm run build   # gera o instalador NSIS em src-tauri/target/release/bundle/nsis
cd src-tauri && cargo test
```

## Publicar uma versão
1. Suba a versão em `package.json`, `src-tauri/Cargo.toml` e `src-tauri/tauri.conf.json`.
2. `git tag v0.1.0 && git push origin v0.1.0`.
3. O GitHub Actions (`.github/workflows/release.yml`) compila no Windows e publica uma Release com o instalador `.exe`.

## Ligar a atualização automática (depois)
Na 0.1.0 o atualizador está desligado: com a chave pública ainda como `TODO`, o app esconde "Verificar atualizações" da bandeja e `check_update` responde que não está configurado. Para ligar:
1. `npx tauri signer generate -w ~/.tauri/habitos.key` (guarde a chave privada e a senha).
2. No repositório, crie os secrets `TAURI_SIGNING_PRIVATE_KEY` (conteúdo do arquivo) e `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
3. Em `src-tauri/tauri.conf.json`: cole a chave pública em `plugins.updater.pubkey` e mude `bundle.createUpdaterArtifacts` para `true`.
4. No workflow: descomente as duas variáveis `TAURI_SIGNING_*` e mude `includeUpdaterJson` para `true`.
A partir daí cada Release publica o `latest.json` que o app consulta.

## Pendências
- Ícones copiados do Anti TDAH; trocar pelos do Hábitos.

Fonte: Inter (SIL OFL 1.1), em `src/fonts`.
