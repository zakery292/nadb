-- Run in a fresh, disposable database on each server.
CREATE TABLE wp_terms (term_id BIGINT UNSIGNED NOT NULL PRIMARY KEY, name VARCHAR(200) NOT NULL);
INSERT INTO wp_terms VALUES (1,'Zinc'),(2,'Amber');
SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
-- MySQL 9.7.4 returns 2,1. NADB 0.1.3 returns 3065.
SELECT DISTINCT t.term_id FROM wp_terms AS t ORDER BY t.name ASC;
-- Continue after the first error. Both engines should now return 3065.
SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION,ONLY_FULL_GROUP_BY';
SELECT DISTINCT t.term_id FROM wp_terms AS t ORDER BY t.name ASC;
