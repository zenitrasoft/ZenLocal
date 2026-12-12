<?php
// Both come from SetEnv in httpd.conf.
$root = $_SERVER['ZENLOCAL_ROOT'] ?? 'C:/ZenLocal';
$port = (int) ($_SERVER['ZENLOCAL_DB_PORT'] ?? 3306);

$cfg['blowfish_secret'] = hex2bin(trim(file_get_contents($root . '/conf/phpmyadmin.secret')));

$cfg['Servers'][1]['host'] = '127.0.0.1';
$cfg['Servers'][1]['port'] = $port;
$cfg['Servers'][1]['auth_type'] = 'config';
$cfg['Servers'][1]['user'] = 'root';
$cfg['Servers'][1]['password'] = '';
$cfg['Servers'][1]['AllowNoPassword'] = true;

$cfg['TempDir'] = $root . '/tmp/phpmyadmin';
$cfg['VersionCheck'] = false;
$cfg['SendErrorReports'] = 'never';
