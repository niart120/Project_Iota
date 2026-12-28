import { writeFileSync } from "node:fs";
import openapiTS, { astToString } from "openapi-typescript";

const types = await openapiTS(new URL("./openapi.json", import.meta.url), {
  defaultNonNullable: false,
});
writeFileSync("schema.d.ts", astToString(types));
