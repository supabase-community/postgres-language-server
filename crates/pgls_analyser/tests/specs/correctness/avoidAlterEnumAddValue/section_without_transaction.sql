-- catalog: none
-- section: up transaction:false
ALTER TYPE status ADD VALUE 'archived';

-- section: down
-- expect_lint/avoidAlterEnumAddValue
ALTER TYPE status ADD VALUE 'deleted';
