# Iconize

<img src="data/iconize.png" width="112" height="112" alt="Iconize Violet">

Iconize меняет иконки приложений в Linux. Для дока и трея можно выбрать разные изображения и настроить их размер от 50 до 300 %.

[Скачать AppImage для Linux x86_64](https://github.com/othoryel/iconize/releases/tag/v1.0.0-beta.2)

## Установка

AppImage использует системные Python 3.10+, Pillow 10+, PyGObject, GTK 4.12+, libadwaita 1.5+ и librsvg.

**Arch Linux**

```sh
sudo pacman -S python python-pillow python-gobject gtk4 libadwaita librsvg
```

**Ubuntu 24.04**

```sh
sudo apt install python3-gi python3-pil gir1.2-gtk-4.0 gir1.2-adw-1 librsvg2-common
```

Запуск из папки со скачанным файлом

```sh
chmod +x Iconize-1.0.0-beta.2-x86_64.AppImage
./Iconize-1.0.0-beta.2-x86_64.AppImage
```

Для запуска из исходников выполните `python3 -m iconize` в корне проекта.

## Замена иконки

1. Выберите приложение и вкладку «Док» или «Трей».
2. Откройте файл, вставьте ссылку или найдите иконку по названию. В меню «Авторы» собраны 1 279 работ из 26 профилей [macOSicons](https://macosicons.com/). Для поиска другого автора введите его @имя или ссылку на профиль.
3. Настройте размер и проверьте результат справа. При 200 % длинная сторона изображения заполняет холст. При 300 % видны центральные две трети этой стороны.
4. Нажмите «Применить». Кнопка «Вернуть исходную» сбрасывает только выбранную вкладку.

**Док и меню приложений.** Iconize создаёт пользовательский ярлык в `~/.local/share/applications/`. Изменения видны в оболочках, которые читают файлы `.desktop`. В KDE Plasma Iconize обновляет кэш через `kbuildsycoca`, если команда установлена.

**Трей.** Поддерживается Ryoku Iris. При первом применении Iconize изменяет `~/.config/quickshell/inir/services/TrayService.qml` и сохраняет рядом копию `TrayService.qml.before-iconize`. Если значок не обновился, перезапустите оболочку. После обновления Ryoku может потребоваться снова применить иконку.

Интерфейс проверен на Arch Linux. Работа панелей GNOME, Plasma и Xfce на других системах пока не проверена.

## Командная строка

```sh
iconize list
iconize search discord
iconize search @wintence
iconize set discord ~/Pictures/discord.png --scale 2.5
iconize reset discord
iconize sync
iconize import-shima
```

Команды `set` и `reset` относятся к доку. Команда `sync` восстанавливает ярлыки и недостающие PNG. Настройки хранятся в `~/.config/iconize/config.json`, копии исходников — в `~/.local/share/iconize/sources/`.
