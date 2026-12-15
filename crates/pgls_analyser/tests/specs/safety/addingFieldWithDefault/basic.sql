-- catalog: none
-- expect_lint/addingFieldWithDefault
ALTER TABLE "core_recipe" ADD COLUMN "foo" integer DEFAULT 10;