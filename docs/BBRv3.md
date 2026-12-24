# گزارش BBRv3 برای Tunnel (Rust + Tokio)

## خلاصه وضعیت

- الگوریتم قبلی: `tune.rs` فقط `net.ipv4.tcp_congestion_control = bbr` را می‌نوشت و فرقی بین BBRv1 و BBRv3 نمی‌گذاشت. روی کرنل‌های معمول لینوکس این همان **BBRv1** است.
- الگوریتم جدید: `tune.rs` ابتدا کرنل را بررسی می‌کند. اگر **BBRv3 واقعی** موجود باشد (ماژول `tcp_bbr` با نسخه ۳، یا ماژول جداگانه `bbr3`)، همان را انتخاب می‌کند. اگر نباشد، صریحاً warning می‌دهد که BBRv3 نیست و BBRv1 فعال شده است. هیچ‌جا BBRv1 یا BBRv2 به نام BBRv3 گزارش نمی‌شود.
- **محدودیت مهم:** BBRv3 تا دسامبر ۲۰۲۶ در کرنل اصلی لینوکس (mainline) نیست. کرنل اصلی فقط BBRv1 دارد. BBRv3 فقط در پچ‌ست رسمی Google (`https://github.com/google/bbr/tree/v3`) یا کرنل‌های توزیعی که آن را دارند (مثل برخی بیلدهای XanMod) وجود دارد.
- **محدودیت دسترسی:** در این اجرا به سرور ایران و سرور خارج دسترسی نداشتم. پس هیچ بنچمارک واقعی «قبل/بعد» اجرا نشده و هیچ کرنلی جایگزین نشده است. همه چیز در کد پروژه، تست‌های محلی و دستورهای آماده برای اجرای شما روی سرورهاست. عددهای واقعی باید با روش پایین روی سرورهای خودتان اندازه‌گیری شود.

## BBRv3 از کجا تشخیص داده می‌شود؟

`tunnel tune --verify` این‌ها را بررسی می‌کند:

1. نسخه کرنل (`/proc/sys/kernel/osrelease`).
2. الگوریتم‌های موجود (`/proc/sys/net/ipv4/tcp_available_congestion_control`)؛ اگر لازم باشد `modprobe tcp_bbr`، `tcp_bbr3` و `bbr3` را امتحان می‌کند.
3. نسخه ماژول (`/sys/module/tcp_bbr/version` یا `modinfo -F version tcp_bbr`):
   - `3` → BBRv3 واقعی (`tcp_bbr` نسخه ۳، مثل کرنل‌های Google v3 / XanMod).
   - خالی → BBRv1 کرنل اصلی (صریحاً «not BBRv3» گزارش می‌شود).
   - `bbr3` در لیست الگوریتم‌ها → ماژول جداگانه BBRv3.
4. الگوریتم فعلی (`tcp_congestion_control`) و qdisc (`default_qdisc`).
5. **اتصال‌های زنده:** با `ss -tinH` تعداد سوکت‌های TCP و تعداد سوکت‌هایی که واقعاً `bbr` یا `bbr3` دارند شمرده می‌شود (نه فقط خروجی sysctl).
6. گزارش آخرین اجرای تیون (`/var/lib/tunnel/tune.json`).

## چه چیزی در کد عوض شد؟

| فایل | تغییر |
| --- | --- |
| `src/tune.rs` | تشخیص BBRv3 (`classify_bbr`، `detect_bbr`)، انتخاب بهترین الگوریتم موجود، هشدار صریح وقتی BBRv3 نیست، پشتیبان‌گیری از فایل‌ها و مقادیر قبلی، `rollback()`، بررسی سوکت‌های زنده با `ss`، گزارش کامل در `tune.json` |
| `src/main.rs` | گزینه‌های `tunnel tune --verify` و `tunnel tune --rollback` |
| `src/commands.rs` | اجرای verify و rollback، خروجی غیرصفر وقتی تنظیم BBR شکست بخورد |
| `src/menu.rs` | گزینه‌های `verify` و `rollback` در منوی Network tuning |
| `install.sh` | بعد از نصب، `tunnel tune --verify` را اجرا و نتیجه را نشان می‌دهد |
| `docs/BBRv3.md` | همین گزارش |

## چه چیزی روی سرورها تنظیم می‌شود؟

`tunnel tune --apply` (و تایمر `tunnel-tune.timer` در بوت و هر ۶۰ دقیقه):

- `/etc/sysctl.d/99-tunnel.conf`: پروفایل کارایی (بافرها، `somaxconn=65535`، `tcp_mtu_probing=1`، `net.ipv6.bindv6only=0`)، qdisc `fq` و الگوریتم BBR (اگر BBRv3 موجود باشد، همان؛ وگرنه `bbr` با هشدار).
- `/etc/modules-load.d/tunnel-bbr.conf`: بارگذاری ماژول BBR در بوت.
- MTU: با `ping -6` اندازه MTU مسیر IPv6 تا سرور مقابل (بازه ۱۲۸۰ تا ۱۵۰۰) اندازه‌گیری و روی اینترفیس پیش‌فرض تنظیم می‌شود.
- قبل از هر تغییر، نسخه پشتیبان در `/var/lib/tunnel/tune-backup/<زمان>/` ذخیره می‌شود (فایل‌های sysctl و ماژول و مقادیر قبلی cc/qdisc/MTU).
- اگر انتخاب الگوریتم شکست بخورد، مقادیر قبلی cc/qdisc خودکار برمی‌گردند و خطا در گزارش می‌آید.
- تنظیمات پروفایل فقط روی بافرها، صف‌ها و BBR است و به SSH یا مسیرهای موجود دست نمی‌زند.

## BBRv3 برای این معماری چه می‌کند و چه نمی‌کند؟

- تونل یک برنامه user-space با Rust + Tokio است. داده‌ها روی **یک اتصال TCP بین دو سرور** (پروتکل multiplex شده v2) رد و بدل می‌شوند و سوکت‌های TCP کاربر به پنل هم TCP هستند. BBR کرنل روی این سوکت‌های TCP اثر می‌گذارد؛ پس BBRv3 مستقیم روی مسیر TCP تونل و TCP پنل اثر دارد.
- **UDP** در مدل Datagram منتقل می‌شود و پروتکل UDP کنترل ازدحام ندارد؛ BBR روی UDP اثر ندارد. این محدودیت UDP است، نه باگ تونل.
- BBRv3 فقط وقتی واقعاً اجرا می‌شود که کرنل سرور آن را داشته باشد. اگر کرنل اصلی باشد، `tunnel tune --apply` BBRv1 را فعال می‌کند و warning می‌دهد.

## اگر BBRv3 می‌خواهید (نیاز به تأیید شما دارد)

جایگزینی کرنل کار پرخطری است و این پروژه به‌طور خودکار انجامش نمی‌دهد. برای BBRv3:

1. کرنل سرور باید با پچ‌ست `google/bbr` شاخه `v3` ساخته شود (یا از توزیعی که آن را دارد استفاده کنید). روی سرورهای مجازی معمولاً بوت با کرنل دلخواه ممکن نیست؛ اول بررسی کنید.
2. قبل از تغییر کرنل، از دسترسی کنسول/بازیابی سرور مطمئن شوید و نسخه پشتیبان کرنل قبلی را نگه دارید.
3. بعد از بوت با کرنل جدید: `sudo tunnel tune --verify` باید `VERIFIED: genuine BBRv3 is selected` بدهد و سپس `sudo tunnel tune --apply`.

اگر کرنل سازگار نیست، این محدودیت فنی است و پروژه هم چیزی را جعل نمی‌کند.

## روش بنچمارک قبل و بعد روی سرورها

این دستورها را خودتان اجرا کنید (اعداد را در گزارش جایگزین کنید):

```bash
# 0) نسخه پشتیبان از تنظیمات فعلی
sudo tunnel tune --verify > /root/bench-before-verify.txt
cat /proc/sys/net/ipv4/tcp_congestion_control
cat /proc/sys/net/ipv4/tcp_available_congestion_control
modinfo -F version tcp_bbr 2>/dev/null || echo "no module version (BBRv1)"

# 1) قبل از تغییر: iperf3 روی مسیر IPv6 بین دو سرور (پورت موقت در فایروال باز شود)
#    سرور ایران:   iperf3 -s -p 5201
#    سرور خارج:    iperf3 -c <IRAN_IPV6> -p 5201 -t 30 -P 8 -J > before.json
#    و برعکس (آپلود): خارج سرور: iperf3 -s -p 5201 ، ایران: iperf3 -c <FOREIGN_IPV6> ...

# 2) اعمال تیون
sudo tunnel tune --apply
sudo tunnel tune --verify

# 3) بعد از تغییر: همان تست‌ها را تکرار کنید
iperf3 -c <IRAN_IPV6> -p 5201 -t 30 -P 8 -J > after.json

# 4) تاخیر، جیتر، پکت‌لاس (از هر دو سمت، ۱۰۰ بسته)
ping -6 -c 100 -i 0.2 <PEER_IPV6> | tail -3

# 5) ریتنسمیشن و وضعیت سوکت‌های تونل در حین بار
ss -tinH | head -50
ss -tinH state established | grep -c bbr          # تعداد اتصال‌های BBR
nstat -az TcpRetransSegs TcpExtTCPLostRetransmit 2>/dev/null || true

# 6) CPU و RAM زیر بار
top -b -n 2 | tail -5
free -m
# روی سرور: systemctl status tunnel  و  journalctl -u tunnel -n 50

# 7) تست هم‌زمانی: صد اتصال TCP و UDP از طریق پورت عمومی تونل
#    bash tests/smoke.sh روی یک ماشین لینوکسی، یا iperf3 -P 50
```

سنجه‌ها: Throughput، سرعت آپلود/دانلود، Latency، Jitter، Packet loss، Retransmissions، پایداری اتصال، CPU/RAM، عملکرد با اتصال هم‌زمان، و تأخیر زیر بار سنگین.

## برگرداندن تغییرات (Rollback)

```bash
sudo tunnel tune --rollback
```

این دستور: الگوریتم ازدحام و qdisc قبلی، MTU قبلی اینترفیس و فایل‌های `/etc/sysctl.d/99-tunnel.conf` و `/etc/modules-load.d/tunnel-bbr.conf` را به وضعیت قبل برمی‌گرداند و `sysctl --system` را اجرا می‌کند. اگر کرنل را خودتان عوض کرده‌اید، برگشت به کرنل قبلی از منوی بوت گراب انجام می‌شود (این پروژه کرنل را عوض نمی‌کند).

## محدودیت‌های باقی‌مانده

- تست و بنچمارک روی سرورهای واقعی انجام نشده (دسترسی سرور داده نشد). اعداد بهبود باید توسط شما اندازه‌گیری شود.
- BBRv3 در کرنل‌های اصلی معمول نیست؛ بدون کرنل دارای BBRv3 فقط BBRv1 فعال می‌شود.
- BBR روی ترافیک UDP اثری ندارد.
- تغییر MTU اینترفیس ممکن است روی مسیرهایی که MTU متفاوت دارند اثر زودگذر داشته باشد؛ `tunnel tune --mtu-auto off` آن را خاموش می‌کند و `tunnel tune --rollback` مقدار قبلی را برمی‌گرداند.
