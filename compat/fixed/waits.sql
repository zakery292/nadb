-- innodb_lock_wait_timeout and lock_wait_timeout: what they take and show.
-- (How long a wait lasts: crates/nadb/tests/waits.rs.)
SELECT @@innodb_lock_wait_timeout, @@session.lock_wait_timeout, @@global.innodb_lock_wait_timeout, @@global.lock_wait_timeout;
SET innodb_lock_wait_timeout=0;
SHOW WARNINGS;
SET SESSION lock_wait_timeout=-1;
SHOW WARNINGS;
SELECT @@innodb_lock_wait_timeout, @@lock_wait_timeout;
SET innodb_lock_wait_timeout=1073741825, lock_wait_timeout=31536001;
SHOW WARNINGS;
SELECT @@innodb_lock_wait_timeout, @@lock_wait_timeout;
SET innodb_lock_wait_timeout=1073741824, lock_wait_timeout=31536000;
SHOW WARNINGS;
SET innodb_lock_wait_timeout=18446744073709551616;
SET innodb_lock_wait_timeout='5';
SET innodb_lock_wait_timeout=1.5;
SET lock_wait_timeout=ON;
SET lock_wait_timeout=NULL;
SET @w=7;
SET @@innodb_lock_wait_timeout=@w, LOCAL lock_wait_timeout=2+3;
SELECT @@innodb_lock_wait_timeout+1, @@local.lock_wait_timeout;
SHOW VARIABLES LIKE '%lock_wait_timeout';
SHOW SESSION VARIABLES WHERE Variable_name = 'lock_wait_timeout';
SHOW GLOBAL VARIABLES LIKE '%lock_wait_timeout';
SELECT @@global.innodb_lock_wait_timeout, @@global.lock_wait_timeout;
SET innodb_lock_wait_timeout=DEFAULT, lock_wait_timeout=DEFAULT;
SHOW VARIABLES LIKE '%lock_wait_timeout';
