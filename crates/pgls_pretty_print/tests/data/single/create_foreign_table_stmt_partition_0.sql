CREATE FOREIGN TABLE measurement_y2016 PARTITION OF measurement (
    logdate NOT NULL,
    CONSTRAINT logdate_set CHECK (note <> '') NO INHERIT
) FOR VALUES FROM ('2016-07-01') TO ('2016-08-01') SERVER archive;
