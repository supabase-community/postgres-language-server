SELECT xmlexists(('/a' || b) PASSING x), xmlexists(('/a' COLLATE "C") PASSING BY REF x);
