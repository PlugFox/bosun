-- Each identity has its own database. The empty scope pauses all its repositories.
CREATE TABLE operator_pause (
    scope TEXT NOT NULL PRIMARY KEY
) STRICT;
