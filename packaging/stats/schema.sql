-- Счётчики: одна строка на неделю и сочетание «версия, система, архитектура, пакет, возраст».
-- Ни адресов, ни идентификаторов установок здесь нет.
CREATE TABLE IF NOT EXISTS pings (
    week    TEXT    NOT NULL, -- понедельник недели (UTC), ГГГГ-ММ-ДД
    version TEXT    NOT NULL,
    os      TEXT    NOT NULL,
    arch    TEXT    NOT NULL,
    pkg     TEXT    NOT NULL,
    age     INTEGER NOT NULL, -- 1 — первая неделя, 2 — до месяца, 3 — до полугода, 4 — старше
    n       INTEGER NOT NULL,
    PRIMARY KEY (week, version, os, arch, pkg, age)
) WITHOUT ROWID;

-- Последний выпуск с GitHub (одна строка): чтобы не спрашивать GitHub на каждый запрос.
CREATE TABLE IF NOT EXISTS latest (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    tag     TEXT    NOT NULL,
    fetched INTEGER NOT NULL  -- секунды Unix
);
