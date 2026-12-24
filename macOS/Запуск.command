#!/bin/bash
cd -- "$(dirname -- "$0")" || exit 1
while true; do
    printf '\nTouareg Diagnostics — офлайн\nАвтор: Анвар · Telegram: @melt28\n1 — открыть отчёт Auto-Scan\n2 — график измерений JSONL\n3 — открыть пример отчёта\n4 — выход\nВыбор: '
    IFS= read -r choice || exit 0
    case "$choice" in
        1|2) printf 'Вставьте путь к файлу без кавычек: '
             IFS= read -r path || exit 0
             if [[ "$choice" = 1 ]]; then ./touareg-report "$path"; else ./vcds-plot "$path"; fi ;;
        3) ./touareg-report examples/partial-scan.json ;;
        4) exit 0 ;;
        *) printf 'Введите число от 1 до 4.\n' ;;
    esac
done
