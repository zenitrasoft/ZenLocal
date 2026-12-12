<?php
// Prepended to LAN-shared projects with auto_prepend_file. WordPress redirects
// to the siteurl stored in its database, e.g. blog.localhost, which a phone
// can't reach. So unless wp-config.php defines them itself, WP_HOME and
// WP_SITEURL are pinned to the host of the request.
(function () {
    $config = $_SERVER['DOCUMENT_ROOT'] . '/wp-config.php';
    if (defined('WP_HOME') || !is_file($config)) {
        return;
    }
    $text = file_get_contents($config);
    if (strpos($text, 'WP_HOME') !== false || strpos($text, 'WP_SITEURL') !== false) {
        return;
    }
    define('WP_HOME', 'http://' . $_SERVER['HTTP_HOST']);
    define('WP_SITEURL', 'http://' . $_SERVER['HTTP_HOST']);
})();
