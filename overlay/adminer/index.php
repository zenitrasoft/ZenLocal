<?php
// Adminer refuses empty passwords by default. root has none on a fresh install,
// and MariaDB only listens on 127.0.0.1, so allow them.
function adminer_object() {
    class ZenLocalAdminer extends Adminer\Adminer {
        function login($login, $password) {
            return true;
        }

        function credentials() {
            $port = $_SERVER['ZENLOCAL_DB_PORT'] ?? 3306;
            return ['127.0.0.1:' . $port, $_GET['username'], Adminer\get_password()];
        }
    }
    return new ZenLocalAdminer;
}

include __DIR__ . '/adminer.php';
