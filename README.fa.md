# Tunnel

تانل معکوس بین **سرور ایران (ورودی)** و **سرور خارج (پنل)** روی **IPv6**.
پشتیبانی از TCP و UDP، چندین اینباند به‌صورت هم‌زمان، تعداد اتصال بالا، نوشته‌شده با **Rust + Tokio** در قالب یک باینری.

نسخه انگلیسی: [README.md](README.md) · گزارش BBRv3: [docs/BBRv3.md](docs/BBRv3.md)

## نحوه کار

```
کاربر --TCP/UDP--> سرور ایران (:پورت_عمومی، شنونده IPv6)
                        |
                        | استخر اتصال‌های مالتی‌پلکس روی IPv6 (:پورت_تانل، TCP یا WebSocket)
                        v
                   سرور خارج  --> 127.0.0.1:پورت_پنل (اینباند پنل VPN شما)
```

* **سرور ایران** (`iran`) نقطه ورود است. کاربران به پورت‌های عمومی آن وصل می‌شوند. روی پورت تانل (پیش‌فرض `7000`، دوپشته `::`) و روی هر پورت عمومی اینباندها گوش می‌دهد.
* **سرور خارج** (`foreign`) سرور پنل است. به آدرس IPv6 سرور ایران وصل می‌شود و تانل را باز نگه می‌دارد.
* هر **تانل** یک اینباند پنل است: نام، پورت پنل، پورت عمومی روی سرور ایران و پروتکل (`tcp`، `udp` یا `both`).
  تانل با `proto = "both"` **همان پورت عمومی را هم‌زمان برای TCP و UDP** باز می‌کند.
* تعداد اینباندها محدود نیست (تا ۵۰۰۰ تانل در هر سرور). یک شماره پورت بین پروتکل‌ها قابل استفاده مجدد است.
* **استخر اتصال‌های مالتی‌پلکس‌شده**: یک یا چند اتصال بین دو سرور همه سرویس‌ها را حمل می‌کنند؛ برای هر اتصال کاربر یا هر تانل، اتصال جداگانه بین دو سرور ساخته نمی‌شود (`src/mux.rs`). با `tunnel setting --pool N` (۱ تا ۸، پیش‌فرض ۲) یا گزینه ۱۰ منو (ویرایش تنظیمات) سرور خارج N اتصال باز نگه می‌دارد و سرور ایران هر استریم جدید را روی اتصال کم‌بارتر می‌گذارد.
* **نوع انتقال**: **WebSocket** خودمان (`ws`، پیش‌فرض، استاندارد RFC 6455، `src/ws.rs`، بدون کتابخانه بیرونی) یا **TCP** ساده (`tcp`). هر دو از یک پورت تانل استفاده می‌کنند: سرور ایران از روی اولین خط تشخیص می‌دهد (`GET ` برای WebSocket، `{` برای JSON خام). روی سرور خارج با `tunnel setting --transport tcp|ws` یا گزینه ۱۰ منو (ویرایش تنظیمات) تنظیم می‌شود.
* **TCP**: هر اتصال کاربر یک استریم در همان اتصال مالتی‌پلکس است؛ داده در فریم‌های ۱۶ کیلوبایتی کپی می‌شود، `TCP_NODELAY`، بدون لایه TLS.
* **UDP**: مدل واقعی Datagram. مرز هر دیتاگرام حفظ می‌شود (هر دیتاگرام یک فریم، هرگز جریان بایت نیست). برای هر آدرس کاربر یک Session با Timeout بی‌کاری ۱۲۰ ثانیه ساخته می‌شود (حداکثر ۱۰۰٬۰۰۰ سشن برای هر اینباند UDP).
* **Backpressure و بافرها**: هر استریم و هر سشن UDP در هر جهت پنجره ۱ مگابایتی دارد. فرستنده وقتی پنجره تمام شود صبر می‌کند و دادهٔ رسیده در صف هر استریم می‌ماند که همین پنجره آن را محدود می‌کند، پس RAM زیر بار سنگین بی‌دلیل زیاد نمی‌شود. خوانندهٔ اتصال بافر ۶۴ کیلوبایتی دارد. فریم‌هایی که در صف نویسنده منتظرند (تا ۱۲۸ فریم) در یک نوشتن تا ۱۲۸ کیلوبایت جمع می‌شوند تا برای هر فریم یک سیستم‌کال جدا انجام نشود. بافر سوکت با تنظیم خودکار کرنل اداره می‌شود (`tunnel tune` سقف rmem/wmem را بالا می‌برد) و تانل خودش `SO_SNDBUF`/`SO_RCVBUF` را تنظیم نمی‌کند.
* **Reconnect**: سرور خارج بعد از قطعی خودش دوباره وصل می‌شود. پورت‌های عمومی و سشن‌های UDP تا ۶ ثانیه زنده می‌مانند؛ اگر هر دو برنامه در حال اجرا باشند (مثلاً قطعی کوتاه شبکه)، سشن‌های UDP با همان سوکت پنل به اتصال جدید وصل می‌شوند. اتصال‌های TCP کاربر با قطعی می‌شکنند و از سمت کلاینت دوباره وصل می‌شوند.
* **MTU و اندازه بسته**: تانل روی TCP است، پس کرنل فریم‌ها را طبق MTU مسیر تقسیم می‌کند (فریم‌های تانل Fragment نمی‌شوند). تانل خودش دیتاگرام UDP را Fragment نمی‌کند؛ `udp_packet_size` (پیش‌فرض ۱۵۰۰) بزرگ‌ترین UDP payload قابل عبور از سرور ایران است و دیتاگرام بزرگ‌تر حذف می‌شود. `tunnel tune` مقدار MTU مسیر IPv6 (۱۲۸۰ تا ۱۵۰۰) را اندازه می‌گیرد و MTU اینترفیس را تنظیم می‌کند.
* امنیت: همه اتصال‌ها با توکن مشترک کد جفت‌سازی احراز هویت می‌شوند (مقایسه با زمان ثابت). API مدیریت فقط روی `127.0.0.1` گوش می‌دهد.

## نصب

روی هر سرور لینوکس (amd64 یا arm64)، با کاربر root:

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash
```

از `sudo bash <(curl ...)` استفاده نکنید. `sudo` توصیفگر فایل مربوط به process substitution را می‌بندد، برای همین bash خطای `/dev/fd/63: No such file or directory` و curl خطای 23 می‌دهد.

نصب‌کننده اول سیستم و پیش‌نیازها را بررسی می‌کند. اگر ابزاری لازم نصب نباشد (`curl`، `tar`، `gzip`، `sha256sum`، `awk`، `sed`، `grep`، `ip`، `ping`، `sysctl`، `modprobe`، `ss`)، آن را با مدیر بسته سرور (`apt`، `dnf`، `yum`، `apk`، `zypper` یا `pacman`) قبل از هر کار دیگری نصب می‌کند. IPv6 را هم بررسی می‌کند و اگر غیرفعال باشد هشدار می‌دهد.
بعد باینری نسخه را دانلود و checksum آن را بررسی می‌کند، نصب می‌کند، نتیجه بررسی BBR/BBRv3 را نشان می‌دهد، سرور را تنظیم می‌کند و منو را باز می‌کند.
اگر stdin پایپ باشد، سوال‌ها از `/dev/tty` خوانده می‌شوند.

### سرور ایران

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash -s -- --role iran --public-addr 2001:db8::1 --tunnel-port 7000
```

اگر فایل `install.sh` را ذخیره کرده‌اید، با همان گزینه‌ها `sudo bash install.sh --role iran ...` را اجرا کنید.

* `--public-addr`: آدرس IPv6 عمومی این سرور (در کد جفت‌سازی قرار می‌گیرد).
* `--tunnel-port`: پورتی که سرور خارج به آن وصل می‌شود (پیش‌فرض `7000`).

سپس کد جفت‌سازی را کپی کنید: `sudo tunnel pair` (یا گزینه ۷ منوی سرور ایران).

### سرور خارج

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash -s -- --role foreign --pair 'tunnel://...'
```

یا بعداً: `sudo tunnel connect 'tunnel://...'`.

### فایل‌های نصب

| مسیر | کاربرد |
| --- | --- |
| `/opt/tunnel/bin/tunnel` | باینری Rust |
| `/usr/local/bin/tunnel` | اسکریپت پوششی دستور `sudo tunnel` |
| `/etc/tunnel/config.toml` | تنظیمات (فقط root) |
| `/var/lib/tunnel/` | فایل‌های وضعیت (گزارش تیون، MTU، پشتیبان تیون) |
| `/var/log/tunnel/tunnel.log` | لاگ سرویس |
| `/etc/systemd/system/tunnel.service` | سرویس (`tunnel run`)، `LimitNOFILE=1048576`، ری‌استارت همیشگی |
| `/etc/systemd/system/tunnel-tune.service` و `tunnel-tune.timer` | تیون شبکه در بوت و هر ۶۰ دقیقه |

منو بعد از نصب و نیز با `sudo tunnel` نمایش داده می‌شود.

## منو

منوی سرور ایران فقط گزینه‌هایی را دارد که روی آن کار می‌کنند. مدیریت تانل (ساخت، ویرایش، حذف، لیست) فقط روی سرور خارج است: سرور خارج لیست تانل‌هایش را می‌فرستد و سرور ایران همان پورت‌های عمومی را باز می‌کند.

| ایران | خارج | کار |
| --- | --- | --- |
| ۱ | ۱ | وضعیت |
| - | ۲ | تانل جدید (یک پورت یا لیست جدا با کاما؛ هر پورت یک تانل `vpn-<port>` با همان پورت روی هر دو سرور) |
| - | ۳ | ویرایش تانل |
| - | ۴ | حذف تانل |
| - | ۵ | لیست تانل‌ها |
| ۲ | ۶ | شروع |
| ۳ | ۷ | توقف |
| ۴ | ۸ | ری‌استارت |
| ۵ | ۹ | لاگ‌ها |
| ۶ | ۱۰ | ویرایش تنظیمات |
| ۷ | ۱۱ | نمایش کد جفت‌سازی (ایران) / اتصال با کد جفت‌سازی (خارج) |
| ۸ | ۱۲ | تیون شبکه (BBR، sysctl، MTU؛ اکشن‌ها: now / verify / rollback / show / on / off / interval / bbr / mtu) |
| ۹ | ۱۳ | نمایش فایل تنظیمات |
| ۱۰ | ۱۴ | بروزرسانی از گیت‌هاب |
| ۱۱ | ۱۵ | حذف کامل Tunnel |
| ۰ | ۰ | خروج |

## دستورها

```text
tunnel setup   --role iran|foreign [--pair CODE | --server IPv6 --port N --token T]
               [--public-addr IPv6] [--tunnel-port N] [--bind-addr ADDR] [--no-service]
tunnel run
tunnel pair
tunnel connect [CODE] [--no-restart]
tunnel new     --local PORT [--remote PORT] [--proto tcp|udp|both] [--name NAME]
tunnel new     --ports PORT,PORT,... [--proto tcp|udp|both]
tunnel edit    NAME [--new-name NAME] [--local PORT] [--remote PORT] [--proto tcp|udp|both]
tunnel delete  NAME [--yes]
tunnel list    [--json]
tunnel status  [--json]
tunnel start | stop | restart | enable | disable
tunnel logs    [-n LINES] [-f]
tunnel tune    [--now | --apply | --show | --verify | --rollback] [--enable | --disable]
               [--interval MIN] [--bbr on|off] [--mtu-auto on|off] [--probe-target HOST] [--quiet]
tunnel setting [--tunnel-port N] [--token T] [--public-addr IPv6] [--server IPv6]
               [--api-port N] [--udp-packet-size N] [--transport tcp|ws] [--pool N]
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
# چند تانل یک‌جا: همان پورت روی هر دو سرور، هر کدام به نام vpn-<port>
sudo tunnel new --ports 443,8443,2053 --proto tcp
# بعداً سمت UDP همان پورت‌ها را اضافه کنید: آن تانل‌ها both می‌شوند
sudo tunnel new --ports 443,8443 --proto udp
sudo tunnel status
sudo tunnel status --json
sudo tunnel tune --verify
```

در گزینه ۲ منوی سرور خارج و با `--ports`، هر پورت از لیست جدا با کاما (مثلاً `443,8443,2053`) یک تانل مجزا به نام `vpn-<port>` است و همان پورت روی پنل خارج و سرور ایران دارد. پروتکل (`tcp`، `udp` یا `both`) یک‌بار برای کل لیست انتخاب می‌شود. اگر پورت از قبل با پروتکل دیگر باشد، تانل `both` می‌شود؛ پورتی که پروتکل را دارد بدون تغییر می‌ماند. پورت‌های رزروشده یا متعارض گزارش و رد می‌شوند و بقیه پورت‌ها اضافه می‌شوند. تنظیمات و ری‌استارت سرویس برای هر لیست فقط یک‌بار انجام می‌شود.

دستورهای `new`، `edit` و `delete` تنظیمات را ذخیره و در صورت نصب بودن سرویس را ری‌استارت می‌کنند.
پورت‌های عمومی را در فایروال سرور ایران باز کنید:

```bash
sudo ufw allow 443/tcp && sudo ufw allow 443/udp
# یا: sudo firewall-cmd --permanent --add-port=443/tcp --add-port=443/udp && sudo firewall-cmd --reload
```

## پروتکل (نسخه ۳، مالتی‌پلکس‌شده، انتقال و استخر اتصال)

* انتقال: یک یا چند اتصال روی IPv6 از سرور خارج به سرور ایران (`bind_addr:tunnel_port`)، **WebSocket** (`ws`، پیش‌فرض، مسیر `/tunnel`، فریم‌های باینری، بدون کتابخانه WebSocket بیرونی) یا **TCP** ساده (`tcp`). سرور ایران روی همان پورت از روی اولین خط تشخیص می‌دهد (`GET ` برای WebSocket، `{` برای JSON خام).
* استخر اتصال (Pool): سرور خارج `pool` اتصال (۱ تا ۸، پیش‌فرض ۲) با یک `pool_id` مشترک باز می‌کند و هر اتصال لیست کامل اینباندها را می‌فرستد. هر استریم TCP یا جریان UDP جدید روی اتصالی می‌رود که کمترین استریم باز را دارد (در حالت برابر، نوبتی). جریان UDP بعد از قطع کوتاه روی هر اتصال زنده‌ای از استخر ادامه می‌یابد؛ پورت‌های عمومی فقط وقتی بسته می‌شوند که همهٔ اتصال‌ها ۶ ثانیه غایب باشند.
* دست‌دادن (Handshake): یک خط JSON (`hello` با توکن، نسخه، پروتکل ۳، `pool_id`، `index`، `pool`، `transport` → `welcome` با نسخه، پروتکل، `udp_packet_size` و قابلیت‌های `mux-v2`، `udp-datagram`، `reconnect`، `pool`، `ws`). رله‌های پروتکل ۲ هنوز با سرور ایران جدید کار می‌کنند (یک اتصال TCP، بدون pool). رله جدید اگر به سرور ایران قدیمی v2 وصل شود خطا می‌گیرد و خودش به یک اتصال TCP با پروتکل ۲ برمی‌گردد. اگر دست‌دادن WebSocket سه بار پشت سر هم رد شود (مثلاً سرور قدیمی یا قطعی شبکه)، رله ۵ دقیقه از TCP ساده با همان pool استفاده می‌کند و بعد دوباره WebSocket را امتحان می‌کند.
* بعد از handshake فریم‌های باینری: `[kind: u8][stream: u32][len: u32][payload]`.
  * فریم‌های نشست (stream 0): `REGISTER` (JSON شامل نام، پروتکل، پورت پنل و پورت عمومی)، `REGISTERED` (JSON نتیجه)، `REGISTER_END` (لیست کامل رسید؛ ایران اینباندهای حذف‌شده را می‌بندد)، `PING` / `PONG` هر ۱۰ ثانیه (اتصال بعد از ۳۵ ثانیه سکوت بسته می‌شود).
  * فریم‌های استریم: `OPEN` (JSON شامل نوع، نام پروکسی، پورت‌ها و resume)، `DATA` (تکه‌های TCP تا ۱۶ کیلوبایت، یا یک دیتاگرام UDP تا ۶۵۵۳۵ بایت)، `WINDOW` (اعتبار بایتی u32)، `FIN` (بستن نیمه)، `RESET` (لغو). شناسه استریم را سرور ایران می‌سازد.
* کنترل جریان: هر استریم/سشن در هر جهت ۱ مگابایت اعتبار اولیه دارد؛ `DATA` از پنجره فرستنده کم می‌کند و گیرنده بعد از نوشتن روی سوکت محلی یا ارسال دیتاگرام، با `WINDOW` اعتبار را برمی‌گرداند.
* دوره مهلت (Grace): با قطع اتصال، ایران شنونده‌های عمومی و سشن‌های UDP را ۶ ثانیه نگه می‌دارد و خارج هم سوکت‌های UDP پنل را ۶ ثانیه. اگر خارج در این مدت دوباره وصل شود، ایران برای هر سشن UDP دوباره `OPEN` با `resume: true` می‌فرستد و خارج همان سوکت پنل را وصل می‌کند.
* کد جفت‌سازی: `tunnel://` + base64url(JSON) شامل نسخه، نوع، آدرس IPv6 سرور ایران، پورت تانل و توکن.

## BBR / BBRv3

`tunnel tune` اگر کرنل BBRv3 واقعی Google را داشته باشد همان را ترجیح می‌دهد و هرگز BBRv1 را به نام BBRv3 گزارش نمی‌کند:

* کرنل دارای BBRv3 (پچ‌ست `google/bbr` شاخه `v3` یا کرنل توزیعی که آن را دارد): ماژول `tcp_bbr` با نسخه `3`، یا ماژول جداگانه `bbr3`. ابزار آن را انتخاب می‌کند و `tunnel tune --verify` می‌نویسد `VERIFIED: genuine BBRv3 is selected`.
* کرنل اصلی لینوکس (تا دسامبر ۲۰۲۶): فقط BBRv1 دارد. ابزار `bbr` (نسخه ۱) را انتخاب می‌کند، نسخه واقعی را در گزارش می‌نویسد و هشدار می‌دهد که BBRv3 به کرنل دارای پچ‌های Google BBRv3 نیاز دارد. هیچ‌وقت کرنل را خودکار عوض نمی‌کند.
* `tunnel tune --verify` هم sysctl و هم **سوکت‌های زنده** را با `ss -tinH` بررسی می‌کند (چند سوکت TCP واقعاً bbr/bbr3 دارند).
* قبل از هر تغییر، فایل‌های sysctl و مقادیر قبلی (cc، qdisc، MTU) در `/var/lib/tunnel/tune-backup/` پشتیبان می‌شوند. `tunnel tune --rollback` آن‌ها را برمی‌گرداند.
* سوکت‌های TCP تونل (خارج↔ایران و ایران↔پنل) الگوریتم انتخاب‌شده را از کرنل می‌گیرند؛ UDP کنترل ازدحام ندارد.
* جزئیات، روش بنچمارک و محدودیت‌ها: [docs/BBRv3.md](docs/BBRv3.md).

سایر تیون‌ها: `/etc/sysctl.d/99-tunnel.conf` (بافرها، `somaxconn=65535`، `tcp_mtu_probing=1`، `net.ipv6.bindv6only=0`، `fq`)، اندازه‌گیری MTU مسیر IPv6 (۱۲۸۰ تا ۱۵۰۰) و MTU اینترفیس. تایمر systemd آن را دوباره اعمال می‌کند (پیش‌فرض هر ۶۰ دقیقه، حداقل ۵). با `tunnel tune --bbr off`، `tunnel tune --mtu-auto off` و `tunnel tune --disable` بخش‌ها را خاموش کنید.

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
udp_packet_size = 1500  # بزرگ‌ترین UDP payload قابل عبور (64-65507)، بزرگ‌تر حذف می‌شود
transport = "ws"        # ws یا tcp (سرور خارج)
pool = 2                # تعداد اتصال‌های موازی بین دو سرور، ۱ تا ۸ (سرور خارج)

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

`GET http://127.0.0.1:7500/api/status` روی سرور ایران و `GET http://127.0.0.1:7400/api/status` روی سرور خارج، JSON با فیلدهای `version`، `role`، `service`، `api`، `connected`، `tunnels` (با `panel_up` برای TCP در سرور خارج) و `proxies` (`online`، `active`، `total`) برمی‌گردانند. خروجی ایران `streams`، `sessions` و `udp_flows` و خروجی خارج `sessions` و `udp_sessions` هم دارد. دستور `tunnel status` این اطلاعات را با بررسی‌های محلی ترکیب می‌کند و نوع انتقال، اندازه استخر و تعداد نشست‌های زنده را نشان می‌دهد؛ در سرور خارج `tunnel status --json` فیلدهای `transport` و `pool` را هم دارد.

## بروزرسانی و حذف

```bash
sudo tunnel update          # دانلود آخرین نسخه گیت‌هاب برای همین CPU و ری‌استارت سرویس
sudo tunnel uninstall --yes # توقف و حذف سرویس، تایمر، فایل‌ها و تنظیمات
```

## ساخت و تست

```bash
cargo build --release --locked
cargo test --locked               # تست‌های واحد + tests/e2e.rs (باینری واقعی، IPv6 loopback، TCP + UDP، مالتی‌پلکس، reconnect)
bash tests/smoke.sh               # تست دود لینوکس با پنل شبیه‌سازی‌شده (در «Deploy Smoke Tests»)
```

فایل‌های انتشار (`v1.1.6`): `tunnel-1.1.6-x86_64-unknown-linux-gnu.tar.gz`، `tunnel-1.1.6-aarch64-unknown-linux-gnu.tar.gz`، `tunnel-1.1.6-checksums.txt`.
ورک‌فلوی `Release` آن‌ها را می‌سازد و ورک‌فلوی `Deploy Smoke Tests` در هر push به `main` تست‌های واحد، نصب روی لینوکس و تست دود IPv6 را اجرا می‌کند.
