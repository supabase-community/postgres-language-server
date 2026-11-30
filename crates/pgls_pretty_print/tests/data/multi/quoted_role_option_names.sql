grant regress_group to regress_bob with ")" option, "MixedCase" true, "a""b" false;

revoke ")" option for regress_group from regress_bob;

grant regress_group to regress_bob with admin option, inherit false, set true;

revoke inherit option for regress_group from regress_bob;
