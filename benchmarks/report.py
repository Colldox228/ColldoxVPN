#!/usr/bin/env python3
"""Builds REPORT.md and bench.csv from a benchmark run directory.

Usage: report.py <results-dir> [<scenario-results-dir>]
Only numbers that were measured appear in the report; missing runs are shown
as "—" and listed as errors.
"""
import csv
import json
import os
import sys

run = sys.argv[1]
rows = [json.loads(l) for l in open(os.path.join(run, "bench.jsonl")) if l.strip()]
env = json.load(open(os.path.join(run, "environment.json")))

LABEL = {
    "wireguard": "WireGuard (wireguard-go)",
    "nqx-quic:cubic": "NQX/QUIC (CUBIC)",
    "nqx-quic:bbr": "NQX/QUIC (BBR)",
    "nqx-tls": "NQX/TLS-TCP",
}


def f(v, nd=0):
    if v is None:
        return "—"
    if isinstance(v, (int, float)):
        return f"{v:.{nd}f}"
    return str(v)


out = []
w = out.append
w(f"# Отчёт о производительности Nyqorix VPN — {env['run_id']}\n")
w("Автоматически сформирован `benchmarks/report.py` из `bench.jsonl`. Все числа измерены; ничего не подставлено вручную.\n")
w("## Среда\n")
w(f"- Дата: {env['date']}; коммит: `{env['git']}`; ядро: `{env['kernel']}`")
w(f"- CPU: {env['cpu']} ({env['cpus']} vCPU); длительность каждого iperf3-теста: {env['duration_s']} с, 1 TCP-поток")
w(f"- WireGuard: `{env['wireguard_go']}` (пользовательская реализация — та же, что в Android-приложении)")
w("- Сеть: network namespaces на одной машине; между клиентом и сервером — мост `nyqorix-labnet` (L2, потери/задержка/полоса, seed 42).")
w("- Потери применяются независимо в каждом направлении (итоговая потеря туда-обратно ≈ 2×p).")
w("- Сервер делает NAT в отдельное пространство «интернет», где работает iperf3.")
inner_cc = env.get("inner_tcp_cc")
if not inner_cc:
    try:
        inner_cc = open("/proc/sys/net/ipv4/tcp_congestion_control").read().strip() + " (прочитано при построении отчёта)"
    except OSError:
        inner_cc = "неизвестно"
w(f"- Контроль перегрузки **внутреннего** TCP (iperf3): `{inner_cc}`. Это важно для результатов с потерями: "
  "BBR почти не реагирует на случайные потери, CUBIC/Reno — сильно. Реальные приложения используют то, что настроено у отправителя.\n")
w("**Ограничения**: это лабораторная оценка на одном хосте (клиент и сервер делят CPU); реальные цифры на VPS и телефоне будут другими. "
  "Ядерный WireGuard на VPS быстрее wireguard-go. Результаты отражают *относительное* поведение протоколов в одинаковых условиях.\n")

clean = [r for r in rows if r.get("condition") == "clean"]
if clean:
    w("## 1. Чистый канал (максимальная пропускная способность, CPU)\n")
    w("| Транспорт | Upload, Мбит/с | Download, Мбит/с | CPU клиента (upload), % | CPU сервера (download), % | RTT p50/p95, мс | RSS клиент/сервер, МБ |")
    w("|---|---|---|---|---|---|---|")
    for r in clean:
        up, dn, p = r.get("upload", {}), r.get("download", {}), r.get("idle_ping", {})
        w(f"| {LABEL.get(r['transport'], r['transport'])} | {f(up.get('mbit'))} | {f(dn.get('mbit'))} | "
          f"{f(up.get('client_cpu_pct'))} | {f(dn.get('server_cpu_pct'))} | {f(p.get('rtt_p50_ms'), 2)}/{f(p.get('rtt_p95_ms'), 2)} | "
          f"{f((r.get('client_rss_kb') or 0) / 1024, 1)}/{f((r.get('server_rss_kb') or 0) / 1024, 1)} |")
    w("")

wan = [r for r in rows if str(r.get("condition", "")).startswith("wan-loss-")]
if wan:
    w("## 2. WAN-подобный канал: RTT 40 мс, узкое место 100 Мбит/с, случайные потери\n")
    w("Download — от сервера к клиенту (типичная загрузка), upload — от клиента. «Ретрансмиты» — повторы внутреннего TCP.\n")
    losses = sorted({r["loss_pct"] for r in wan})
    trs = [t for t in LABEL if any(r["transport"] == t for r in wan)]
    for direction, title in (("download", "Download, Мбит/с"), ("upload", "Upload, Мбит/с")):
        w(f"### {title}\n")
        w("| Транспорт | " + " | ".join(f"потери {l}%" for l in losses) + " |")
        w("|---|" + "---|" * len(losses))
        for t in trs:
            cells = []
            for l in losses:
                m = next((r for r in wan if r["transport"] == t and r["loss_pct"] == l), None)
                cells.append(f(m.get(direction, {}).get("mbit"), 1) if m and "error" not in m else "—")
            w(f"| {LABEL[t]} | " + " | ".join(cells) + " |")
        w("")
    w("### Задержка в простое (50 ping через туннель), p50 / p95, мс; потери ping, %\n")
    w("| Транспорт | " + " | ".join(f"потери {l}%" for l in losses) + " |")
    w("|---|" + "---|" * len(losses))
    for t in trs:
        cells = []
        for l in losses:
            m = next((r for r in wan if r["transport"] == t and r["loss_pct"] == l), None)
            p = (m or {}).get("idle_ping", {})
            cells.append(f"{f(p.get('rtt_p50_ms'), 1)} / {f(p.get('rtt_p95_ms'), 1)}; {f(p.get('loss_pct'), 0)}%" if p else "—")
        w(f"| {LABEL[t]} | " + " | ".join(cells) + " |")
    w("")
    # Factual comparison at the highest loss.
    hl = max(losses)
    wg = next((r for r in wan if r["transport"] == "wireguard" and r["loss_pct"] == hl), None)
    if wg and wg.get("download", {}).get("mbit"):
        w(f"### Сравнение с WireGuard при потерях {hl}% (download)\n")
        for t in trs:
            if t == "wireguard":
                continue
            m = next((r for r in wan if r["transport"] == t and r["loss_pct"] == hl), None)
            if m and m.get("download", {}).get("mbit") is not None:
                ratio = m["download"]["mbit"] / wg["download"]["mbit"]
                w(f"- {LABEL[t]}: {ratio:.2f}× от WireGuard ({m['download']['mbit']:.1f} vs {wg['download']['mbit']:.1f} Мбит/с)")
        w("")

mtu = [r for r in rows if r.get("condition") == "mtu"]
if mtu:
    w("## 3. Влияние MTU туннеля (чистый канал)\n")
    w("| Транспорт | MTU | Upload, Мбит/с | Download, Мбит/с |")
    w("|---|---|---|---|")
    for r in mtu:
        w(f"| {LABEL.get(r['transport'], r['transport'])} | {r['tunnel_mtu']} | {f(r['upload'].get('mbit'))} | {f(r['download'].get('mbit'))} |")
    w("")

errors = [r for r in rows if r.get("error") or r.get("upload", {}).get("error") or r.get("download", {}).get("error")]
if errors:
    w("## Ошибки при измерениях\n")
    for r in errors:
        w(f"- {r.get('condition')} / {r.get('transport')}: {r.get('error') or r.get('upload', {}).get('error') or r.get('download', {}).get('error')}")
    w("")

open(os.path.join(run, "REPORT.md"), "w").write("\n".join(out))

with open(os.path.join(run, "bench.csv"), "w", newline="") as fh:
    cw = csv.writer(fh)
    cw.writerow(["condition", "transport", "loss_pct", "one_way_delay_ms", "rate_mbit", "tunnel_mtu",
                 "upload_mbit", "download_mbit", "upload_retransmits", "download_retransmits",
                 "client_cpu_pct_up", "server_cpu_pct_down", "ping_p50_ms", "ping_p95_ms", "ping_loss_pct"])
    for r in rows:
        up, dn, p = r.get("upload", {}), r.get("download", {}), r.get("idle_ping", {})
        cw.writerow([r.get("condition"), r.get("transport"), r.get("loss_pct"), r.get("one_way_delay_ms"), r.get("rate_mbit"),
                     r.get("tunnel_mtu"), up.get("mbit"), dn.get("mbit"), up.get("retransmits"), dn.get("retransmits"),
                     up.get("client_cpu_pct"), dn.get("server_cpu_pct"), p.get("rtt_p50_ms"), p.get("rtt_p95_ms"), p.get("loss_pct")])
print(os.path.join(run, "REPORT.md"))
