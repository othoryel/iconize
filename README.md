# Iconize

Отдельное приложение для смены иконок приложений в Linux. Вынесено из раздела App icons в Shima, но работает само по себе, без Shima и без quickshell.

## Как это работает

Оверрайд хранится в своём конфиге `~/.config/iconize/config.json` и зеркалится в теневой `.desktop` в `~/.local/share/applications/`. Пользовательская запись перекрывает системную для всех: док, лаунчер, поиск. Масштаб 0.5-2.0 рендерится в PNG 1024x1024 на прозрачном холсте. `.icns` тоже конвертируется в PNG.

## Установка

```bash
pip install -e .
```

Нужны Python 3.10+, Pillow, GTK4 и libadwaita.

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

Кнопка в шапке или команда `import-shima` переносит `appIconOverrides` и `appIconSizes` из `~/.config/ryoku/shell.json` в конфиг этого приложения и сразу применяет их.

## Публикация на GitHub

Репозиторий локально готов. Для публикации нужен логин в GitHub:

```bash
gh auth login
gh repo create iconize --public --source=. --push
```
