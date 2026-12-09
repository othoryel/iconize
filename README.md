# Iconize

> **Бета-версия v1.0.** Пока работает только на Arch Linux.

Iconize — отдельное приложение для смены иконок приложений. Оно выросло из раздела App icons в Shima, но работает само по себе: без Shima и без quickshell.

## Как это работает

Замена иконки хранится в конфиге приложения `~/.config/iconize/config.json` и дублируется в пользовательский файл `.desktop` в `~/.local/share/applications/`. Такой файл перекрывает системный, поэтому новая иконка видна везде: в доке, лаунчере и поиске.

Масштаб 0.5–2.0 рендерится в PNG 1024×1024 на прозрачном холсте. Файлы `.icns` тоже конвертируются в PNG.

## Установка

Только Arch Linux:

```bash
sudo pacman -S python python-pillow gtk4 libadwaita
pip install -e .
```

Готовую сборку AppImage можно скачать в разделе Releases. Она пока рассчитана на Arch Linux и использует системные Python, GTK4, libadwaita и Pillow.

## Использование

```bash
iconize
iconize list
iconize set zen /путь/к/иконке.png --scale 1.2
iconize reset zen
iconize reset-all
iconize sync
iconize import-shima
```

## Импорт из Shima

Кнопка в шапке окна или команда `import-shima` переносит `appIconOverrides` и `appIconSizes` из `~/.config/ryoku/shell.json` в конфиг Iconize и сразу применяет их.
