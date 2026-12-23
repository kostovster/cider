-- Each series stores whether the seasons it gains later download, and each
-- request whether its approval switched that on.
--
-- `series.monitors_new_seasons` is what the New seasons switch of a series
-- shows. Until now a new season arrived monitored while any season of its series
-- was, so exactly those series start with it on: nothing downloads that did not
-- before, and no season or episode changes. An ended series keeps it for the day
-- it goes on. `requests.turned_on_new_seasons` is 1 for a request whose approval
-- switched it on; which of the requests stored by then did, 0135 works out.
--
-- ROLLBACK: an older image does not read these columns. Restore the pre-upgrade
-- snapshot, or, with ciderd stopped, run only this version's steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which drop the columns and delete
-- this version; every series and request is kept, and a new season follows the
-- seasons again. The rest of that file goes on down to v0.50.0. CHANGELOG.md
-- names the version that runs it.

ALTER TABLE series
    ADD COLUMN monitors_new_seasons INTEGER NOT NULL DEFAULT 0
        CHECK (monitors_new_seasons IN (0, 1));

UPDATE series
   SET monitors_new_seasons = 1
 WHERE EXISTS (SELECT 1 FROM seasons
                WHERE seasons.series_id = series.id AND seasons.monitored = 1);

ALTER TABLE requests
    ADD COLUMN turned_on_new_seasons INTEGER NOT NULL DEFAULT 0
        CHECK (turned_on_new_seasons IN (0, 1));
