# Tunnel

تانل معکوس بین **سرور ایران (ورودی)** و **سرور خارج (پنل)** روی **IPv6**.
پشتیبانی از TCP و UDP، چندین اینباند به‌صورت هم‌زمان، تعداد اتصال بالا، نوشته‌شده با **Rust + Tokio** در قالب یک باینری.

نسخه انگلیسی: [README.md](README.md)

## نحوه کار

```
کاربر --TCP/UDP--> سرور ایران (:پورت_عمومی، شنونده IPv6)
                        |
                        | تانل: اتصال کنترل + اتصال داده روی IPv6/پورت_تانل
                        v
                   سرور خارج  --> 127.0.0.1:پورت_پنل (اینباند پنل VPN شما)
```

* **سرور ایران** (`iran`) نقطه ورود است. کاربران به پورت‌های عمومی آن وصل می‌شوند. روی پورت تانل (پیش‌فرض `7000`، دوپشته `::`) و روی هر پورت عمومی اینباندها گوش می‌دهد.
* **سرور خارج** (`foreign`) سرور پنل است. به آدرس IPv6 سرور ایران وصل می‌شود و تانل را باز نگه می‌دارد. ترافیک ورودی به `127.0.0.1:<پورت پنل>` روی سرور خارج منتقل می‌شود.
* هر **تانل** یک اینباند پنل است: نام، پورت پنل، پورت عمومی روی سرور ایران و پروتکل (`tcp`، `udp` یا `both`).
  تانل با `proto = "both"` **همان پورت عمومی را هم‌زمان برای TCP و UDP** باز می‌کند.
* تعداد اینباندها محدود نیست (تا ۵۰۰۰ تانل در هر سرور). هر اینباند می‌تواند `tcp`، `udp` یا `both` باشد؛ یک شماره پورت بین پروتکل‌ها قابل استفاده مجدد است.
* بیشترین سرعت: مسیر داده یک کپی مستقیم بایت روی یک اتصال TCP جدا برای هر اتصال کاربر است (بافر ۶۴ کیلوبایتی، `TCP_NODELAY`، بدون mux و بدون لایه TLS). هر اتصال کاربر یک اتصال داده می‌گیرد و اتصال‌های دیگر را کند نمی‌کند.
* امنیت: همه اتصال‌های کنترل و داده با توکن مشترک داخل کد جفت‌سازی احراز هویت می‌شوند (مقایسه با زمان ثابت). API مدیریت فقط روی `127.0.0.1` گوش می‌دهد.

## نصب

روی هر سرور لینوکس (amd64 یا arm64)، با کاربر root:

```bash
sudo bash <(curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh)
```

نصب‌کننده باینری نسخه را دانلود و نصب می‌کند، سرور را تنظیم می‌کند و منو را باز می‌کند.
اگر stdin پایپ باشد، سوال‌ها از `/dev/tty` خوانده می‌شوند.

### سرور ایران

```bash
sudo bash install.sh --role iran --public-addr 2001:db8::1 --tunnel-port 7000
```

* `--public-addr`: آدرس IPv6 عمومی این سرور (در کد جفت‌سازی قرار می‌گیرد).
* `--tunnel-port`: پورتی که سرور خارج به آن وصل می‌شود (پیش‌فرض `7000`).

سپس کد جفت‌سازی را کپی کنید: `sudo tunnel pair` (یا گزینه ۱۱ منو).

### سرور خارج

```bash
sudo bash install.sh --role foreign --pair 'tunnel://...'
```

یا بعداً: `sudo tunnel connect 'tunnel://...'`.

### فایل‌های نصب

| مسیر | کاربرد |
| --- | --- |
| `/opt/tunnel/bin/tunnel` | باینری Rust |
| `/usr/local/bin/tunnel` | اسکریپت پوششی دستور `sudo tunnel` |
| `/etc/tunnel/config.toml` | تنظیمات (فقط root) |
| `/var/lib/tunnel/` | فایل‌های وضعیت (گزارش تیون، MTU) |
| `/var/log/tunnel/tunnel.log` | لاگ سرویس |
| `/etc/systemd/system/tunnel.service` | سرویس (`tunnel run`)، `LimitNOFILE=1048576`، ری‌استارت همیشگی |
| `/etc/systemd/system/tunnel-tune.service` و `tunnel-tune.timer` | تیون شبکه در بوت و هر ۶۰ دقیقه |

منو بعد از نصب و نیز با `sudo tunnel` نمایش داده می‌شود.

## منو

| گزینه | کار |
| --- | --- |
| ۱ | وضعیت |
| ۲ | تانل جدید |
| ۳ | ویرایش تانل |
| ۴ | حذف تانل |
| ۵ | لیست تانل‌ها |
| ۶ | شروع |
| ۷ | توقف |
| ۸ | ری‌استارت |
| ۹ | لاگ‌ها |
| ۱۰ | ویرایش تنظیمات |
| ۱۱ | نمایش کد جفت‌سازی (ایران) / اتصال با کد جفت‌سازی (خارج) |
| ۱۲ | تیون شبکه |
| ۱۳ | نمایش فایل تنظیمات |
| ۱۴ | بروزرسانی از گیت‌هاب |
| ۱۵ | حذف کامل Tunnel |
| ۰ | خروج |

## دستورها

```text
tunnel setup   --role iran|foreign [--pair CODE | --server IPv6 --port N --token T]
               [--public-addr IPv6] [--tunnel-port N] [--bind-addr ADDR] [--no-service]
tunnel run
tunnel pair
tunnel connect [CODE] [--no-restart]
tunnel new     --local PORT [--remote PORT] [--proto tcp|udp|both] [--name NAME]
tunnel edit    NAME [--new-name NAME] [--local PORT] [--remote PORT] [--proto tcp|udp|both]
tunnel delete  NAME [--yes]
tunnel list    [--json]
tunnel status  [--json]
tunnel start | stop | restart | enable | disable
tunnel logs    [-n LINES] [-f]
tunnel tune    [--now | --apply | --show] [--enable | --disable] [--interval MIN]
               [--bbr on|off] [--mtu-auto on|off] [--probe-target HOST] [--quiet]
tunnel setting [--tunnel-port N] [--token T] [--public-addr IPv6] [--server IPv6]
               [--api-port N] [--udp-packet-size N]
tunnel update  [--force]
tunnel uninstall [--yes]
tunnel                         (منوی تعاملی)
```

مثال:

```bash
# سرور خارج: اینباند پنل روی 443، پورت عمومی 443 روی ایران، TCP و UDP
sudo tunnel new --name vless-443 --local 443 --remote 443 --proto both
# اینباند دیگر: فقط UDP، پورت عمومی 8443 به پنل 8443
sudo tunnel new --name hysteria --local 8443 --proto udp
sudo tunnel status
sudo tunnel status --json
```

دستورهای `new`، `edit` و `delete` تنظیمات را ذخیره و در صورت نصب بودن سرویس را ری‌استارت می‌کنند.
پورت‌های عمومی را در فایروال سرور ایران باز کنید:

```bash
sudo ufw allow 443/tcp && sudo ufw allow 443/udp
# یا: sudo firewall-cmd --permanent --add-port=443/tcp --add-port=443/udp && sudo firewall-cmd --reload
```

## پروتکل (نسخه ۱)

* انتقال: TCP روی IPv6 بین دو سرور؛ یک شنونده مشترک در سمت ایران (`bind_addr:tunnel_port`).
* اتصال کنترل: پیام‌های JSON خط‌به‌خط، بررسی توکن در `hello`، keepalive هر ۱۰ ثانیه، بستن اتصال بعد از ۳۵ ثانیه سکوت.
  پیام‌ها: `hello`، `welcome`، `register`، `registered`، `open`، `open_failed`، `keepalive`.
* اتصال داده: سرور خارج برای هر اتصال کاربر یک اتصال TCP دوم به سرور ایران باز می‌کند، `data` hello (`id`، توکن، پروکسی) می‌فرستد و سپس بایت‌ها را منتقل می‌کند.
  سرور ایران آن را با `open` متناظر جفت می‌کند و داده را در دو جهت کپی می‌کند.
* TCP: جریان خام بایت با بافر ۶۴ کیلوبایتی در هر جهت.
* UDP: سوکت UDP عمومی در اختیار سرور ایران است. برای هر آدرس کاربر یک flow ساخته می‌شود؛ دیتاگرام‌ها با فریم (`u16` طول + داده، حداکثر ۶۵۵۳۵ بایت) منتقل می‌شوند. flow بی‌استفاده بعد از ۱۲۰ ثانیه حذف می‌شود؛ حداکثر ۱۰۰٬۰۰۰ flow.
* کد جفت‌سازی: `tunnel://` + base64url(JSON) شامل نسخه، نوع، آدرس IPv6 سرور ایران، پورت تانل و توکن.

## کارایی

* تعداد اینباندها نامحدود (حداکثر ۵۰۰۰ تانل، هر کدام یک یا دو پورت عمومی).
* مسیر داده جدا برای هر اتصال؛ بدون mux و بدون توقف پشت سر هم (head-of-line).
* `TCP_NODELAY` روی سوکت‌های کنترل و داده، `SO_REUSEADDR`، و `LimitNOFILE=1048576` در یونیت systemd.
* تیون شبکه (`tunnel tune`) فایل `/etc/sysctl.d/99-tunnel.conf` را می‌نویسد: BBR + fq، بافر بزرگ‌تر، `somaxconn=65535`، `net.ipv6.bindv6only=0` و پروب MTU روی IPv6.
  تایمر systemd آن را دوباره اعمال می‌کند (پیش‌فرض هر ۶۰ دقیقه، حداقل ۵) و MTU مسیر IPv6 تا هدف پروب (پیش‌فرض: سرور مقابل) را در بازه ۱۲۸۰ تا ۱۵۰۰ دوباره اندازه می‌گیرد.
  با `tunnel tune --bbr off`، `tunnel tune --mtu-auto off` و `tunnel tune --disable` می‌توانید بخش‌ها را خاموش کنید.

## فایل تنظیمات (`/etc/tunnel/config.toml`)

```toml
version = 1
role = "foreign"
tunnel_port = 7000
bind_addr = "::"
public_addr = ""
foreign_addr = "2001:db8::1"
api_port = 0            # 0 = پیش‌فرض (ایران 7500، خارج 7400)، فقط 127.0.0.1
token = "..."
udp_packet_size = 1500

[[tunnels]]
name = "vless-443"
local_port = 443
remote_port = 443
proto = "both"

[tuning]
enabled = true
bbr = true
mtu_auto = true
interval_min = 60
probe_target = ""
mtu_min = 1280
mtu_max = 1500
```

متغیرهای محیطی (برای پوشش و تست‌ها): `TUNNEL_ETC`، `TUNNEL_STATE`، `TUNNEL_LOG`، `TUNNEL_OPT`.

## API وضعیت

`GET http://127.0.0.1:7500/api/status` روی سرور ایران و `GET http://127.0.0.1:7400/api/status` روی سرور خارج، JSON با فیلدهای `version`، `role`، `service`، `api`، `connected`، `tunnels` (با `panel_up` برای TCP در سرور خارج) و `proxies` (`online`، `active`، `total`) برمی‌گردانند. دستور `tunnel status` این اطلاعات را با بررسی‌های محلی ترکیب می‌کند.

## بروزرسانی و حذف

```bash
sudo tunnel update          # دانلود آخرین نسخه گیت‌هاب برای همین CPU و ری‌استارت سرویس
sudo tunnel uninstall --yes # توقف و حذف سرویس، تایمر، فایل‌ها و تنظیمات
```

## ساخت و تست

```bash
cargo build --release --locked
cargo test --locked               # تست‌های واحد + tests/e2e.rs (باینری واقعی، IPv6 loopback، TCP + UDP)
bash tests/smoke.sh               # تست دود لینوکس با پنل شبیه‌سازی‌شده (در «Deploy Smoke Tests»)
```

فایل‌های انتشار (`v1.0.0`): `tunnel-1.0.0-x86_64-unknown-linux-gnu.tar.gz`، `tunnel-1.0.0-aarch64-unknown-linux-gnu.tar.gz`، `tunnel-1.0.0-checksums.txt`.
ورک‌فلوی `Release` آن‌ها را می‌سازد و ورک‌فلوی `Deploy Smoke Tests` در هر push به `main` تست‌های واحد، نصب روی لینوکس و تست دود IPv6 را اجرا می‌کند.
