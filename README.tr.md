# ZenLocal

[English](README.md) | Türkçe

Windows için yerel PHP sunucusu. Apache, PHP ve MariaDB'yi tek bir küçük
pencereden yönetirsiniz; elle düzenlemeniz gereken bir config dosyası yok.

**[ZenLocal 1.0.2'yi indir](https://github.com/zenitrasoft/ZenLocal/releases/latest)**
(Windows 10 ve 11, 64 bit). Ücretsizdir, hesap açmanız gerekmez.

Uygulamanın arayüzü İngilizce.

![ZenLocal](screenshots/main.png)

## İçinde ne var

Apache 2.4.72, PHP 8.5.13, MariaDB 12.3.4 LTS, phpMyAdmin 5.2.3,
Adminer 6.3.2, Composer 2.11.4 ve Mailpit 1.34.1.

Farklı bir PHP ya da MariaDB sürümü panelden indirilebilir; Apache veya
MariaDB'nin altındaki sürüm numarasına tıklayıp istediğinizi seçin.

## Projeler

`C:\ZenLocal\www` altındaki her klasör ayrı bir site. `dukkan` adında bir
klasör oluşturduğunuzda site `http://dukkan.localhost` adresinden açılır;
config dosyasına satır eklemeniz ya da bir şeyi yeniden başlatmanız gerekmez.

`dukkan.test` gibi bir adres isterseniz ayarlardan .test adreslerini açın.
ZenLocal hosts dosyasını güncel tutar, dosya her değiştiğinde de Windows izin
ister.

**New project** boş bir site oluşturur ya da WordPress, Laravel veya MyBB
kurar. WordPress wordpress.org'dan indirilir, veritabanı oluşturulur ve
`wp-config.php` doldurulur; size yalnızca dili, site adını ve yönetici hesabını
belirlemek kalır. Laravel Composer ile kurulur, ardından veritabanı oluşturulur,
`.env` yazılır ve migration'lar çalıştırılır. MyBB ise bilgiler doldurulmuş
halde kurulum sihirbazının veritabanı adımında açılır.

![Yeni proje](screenshots/new-project.png)

Projeler kopyalanabilir ya da veritabanıyla birlikte silinebilir. Silerken önce
veritabanı yedeklenir, klasör de Geri Dönüşüm Kutusu'na gönderilir.

## HTTPS

Ayarlardan "Open projects over HTTPS" seçeneğini açtığınızda her proje
`https://ad.test` adresinden de açılır. ZenLocal kendi sertifika otoritesini
(CA) oluşturur ve Windows ona güvenip güvenmeyeceğinizi bir kez sorar. Bundan
sonra tarayıcılar, curl, PHP ve Node.js sertifikaları uyarı vermeden kabul
eder. Sonradan eklenen bir klasörün sertifikası, klasörü panelden ilk
açtığınızda oluşturulur.

## Telefonda açma

Her projenin bir telefon düğmesi var. Bu düğme yalnızca o projeyi yerel ağda
paylaşır ve telefonla okutabileceğiniz bir QR kodu gösterir. Projeye sadece
özel ağlardaki cihazlar erişebilir; phpMyAdmin, Adminer ve `.env` gibi nokta
ile başlayan dosyalar kapalı kalır. Paylaşımı durdurduğunuzda port tekrar
kapanır.

![Telefonda açmak](screenshots/phone.png)

## Veritabanları

Host `127.0.0.1`, port `3306`, kullanıcı `root`, şifre boş. phpMyAdmin ve
Adminer'ı panelden açabilirsiniz.

MariaDB çalıştığı sürece bütün veritabanları günde bir kez yedeklenir. Son 10
yedek, iki hafta boyunca günde bir yedek ve silinmiş bir veritabanının son
yedeği saklanır. Herhangi biri yedekler penceresinden geri yüklenebilir. Aynı
pencereden her boyutta `.sql` dosyasını içe aktarabilirsiniz; yeni bir ad
girerseniz veritabanı oluşturulur, içe aktarmadan önce de her şey yedeklenir.

MariaDB bir gün başlamazsa ZenLocal onu en son yedekten yeniden ayağa
kaldırabilir. Eski veri klasörü silinmez, kenara alınır.

## PHP

Upload boyutu, bellek limiti, süre limiti, hata gösterimi ve eklentiler PHP
ayarları penceresinden değiştirilir; php.ini'yi elle düzenlemeniz gerekmez.
Xdebug tek bir onay kutusuyla açılır ve 9003 portunu dinler. Varsayılan
değerler 256 MB upload, 512 MB bellek ve sayfa başına 2 dakika; bu da WordPress
içe aktarmaları ve büyük formlar için yeterli.

![PHP ayarları](screenshots/php.png)

## Terminalde

Ayarlardaki "In terminals" seçeneklerini işaretlerseniz `php`, `composer`,
`node` ve `npm` her yeni terminal penceresinde kullanılabilir. Node.js güncel
LTS sürümüdür ve seçeneği ilk açtığınızda nodejs.org'dan indirilir. Kendi
kurduğunuz bir Node.js varsa PATH'te o önde kalır.

![Ayarlar](screenshots/settings.png)

## E-posta

Projelerinizin gönderdiği mailler bilgisayarın dışına çıkmaz, ZenLocal'ın
içindeki Inbox'a düşer. PHP'nin `mail()` fonksiyonu ek ayar istemeden çalışır;
framework'ler SMTP için `127.0.0.1:1025` adresini kullanabilir.

![Gelen kutusu](screenshots/inbox.png)

## Bir şey ters giderse

Bir port doluysa ZenLocal onu hangi programın kullandığını gösterir ve yerine
boş bir port önerir. Bir sunucu kendiliğinden durursa bunu hemen görürsünüz;
logunu da panelden açabilirsiniz.

![Dolu port](screenshots/port.png)

## Günlük kullanım

Pencereyi kapatınca sunucular durmaz; ZenLocal saatin yanındaki bildirim
alanında çalışmaya devam eder. Tamamen kapatmak için oradaki simgeyi kullanın.
Windows açılırken başlayıp sunucuları kendiliğinden çalıştırabilir. Koyu tema
da var.

![Koyu tema](screenshots/main-dark.png)

ZenLocal açılırken güncelleme olup olmadığına bakar. Güncellemeyi kurmayı
seçtiğinizde dosya indirilir, sunucular durdurulur, kurulum yapılır ve ZenLocal
yeniden açılır. Güncellemeler imzalıdır; imza, kurulum çalışmadan önce
doğrulanır.

## Dosyalar nerede

```
C:\ZenLocal
  www\        projeleriniz, her biri ayrı klasörde
  data\       MariaDB veritabanları
  backups\    günlük veritabanı yedekleri
  conf\php.d\ kendi PHP .ini dosyalarınız
  conf\my.d\  kendi MariaDB .cnf dosyalarınız
  vhosts\     kendi Apache .conf dosyalarınız
  logs\       sunucu logları
```

ZenLocal `httpd.conf`, `php.ini` ve `my.ini` dosyalarını her başlatmada
yeniden yazar. Kendi ayarlarınızı `php.d`, `my.d` ya da `vhosts` içine koyun;
bunlara dokunulmaz. Proje klasörü ayarlardan istediğiniz yere taşınabilir.

ZenLocal'ı güncellemek ya da kaldırmak `C:\ZenLocal` klasörüne dokunmaz,
projeleriniz ve veritabanlarınız yerinde kalır. Kaldırma sırasında ZenLocal
PATH'ten çıkarılır ve sertifikası silinir (Windows önce onay ister). Her şeyi
silmek isterseniz kaldırırken "Also delete C:\ZenLocal" kutusunu işaretleyin;
klasör içindeki projeler, veritabanları ve yedeklerle birlikte silinir, hosts
dosyasındaki ZenLocal satırları da temizlenir.

## Kurulum

Kurulum dosyası 66 MB. Yalnızca sizin kullanıcı hesabınıza kurulur, yönetici
yetkisi istemez. Kurulduktan sonra yaklaşık 360 MB yer kaplar.

ZenLocal henüz kod imzalı olmadığı için Windows "Windows bilgisayarınızı
korudu" uyarısı gösterebilir. **Ek bilgi**'ye, ardından
**Yine de çalıştır**'a tıklayın.

## Soru ve sorunlar

Bir [issue](https://github.com/zenitrasoft/ZenLocal/issues) açın. Başlamayan
bir sunucu varsa yanındaki log düğmesine tıklayıp orada yazanları da ekleyin.

## Kaynaktan derleme

[BUILDING.md](BUILDING.md) dosyasına bakın (İngilizce).

## Lisans

ZenLocal ücretsiz ve özgür bir yazılımdır, yalnızca GNU General Public License
v3.0 ile lisanslanır ([LICENSE](LICENSE) dosyasına bakın). ZenLocal adı ve
logosu ZenitraSoft'a aittir ve lisansın kapsamında değildir.

İçindeki programlar kendi lisanslarıyla gelir: Apache License 2.0 (Apache), PHP
License (PHP), GPL v2 (MariaDB, phpMyAdmin), Apache 2.0 ya da GPL v2 (Adminer),
MIT (Composer, Mailpit). [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)
bunları kaynaklarıyla ve ZenLocal'ın derlendiği kütüphanelerle birlikte
listeler; ZenLocal.exe'nin yanına da kurulur. MariaDB ve phpMyAdmin'in kaynak
kodu her yayına eklenir.

© 2026 ZenitraSoft
