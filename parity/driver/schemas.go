package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
	"github.com/santhosh-tekuri/jsonschema/v6"
)

// loadSchemas compiles every JSON Schema under dir (`*.schema.json`), by its
// `$id`, with `format` asserted.
func loadSchemas(dir string) (map[string]*jsonschema.Schema, error) {
	c := jsonschema.NewCompiler()
	c.AssertFormat()
	var ids []string
	err := filepath.WalkDir(dir, func(path string, e fs.DirEntry, err error) error {
		if err != nil || e.IsDir() || !strings.HasSuffix(path, ".schema.json") {
			return err
		}
		f, err := os.Open(path)
		if err != nil {
			return err
		}
		defer f.Close()
		doc, err := jsonschema.UnmarshalJSON(f)
		if err != nil {
			return fmt.Errorf("%s: %w", path, err)
		}
		m, _ := doc.(map[string]any)
		id, _ := m["$id"].(string)
		if id == "" {
			return fmt.Errorf("%s has no $id", path)
		}
		if err := c.AddResource(id, doc); err != nil {
			return fmt.Errorf("%s: %w", path, err)
		}
		ids = append(ids, id)
		return nil
	})
	if err != nil {
		return nil, fmt.Errorf("the schemas under %s: %w", dir, err)
	}
	out := map[string]*jsonschema.Schema{}
	for _, id := range ids {
		s, err := c.Compile(id)
		if err != nil {
			return nil, fmt.Errorf("compiling %s: %w", id, err)
		}
		out[id] = s
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("no schema under %s", dir)
	}
	return out, nil
}

// jsonValue is v, a decoded CBOR value, as JSON has it, or why JSON cannot
// represent it.
func jsonValue(v any) (any, error) {
	switch v := v.(type) {
	case nil, bool, string, int64:
		return v, nil
	case uint64:
		return v, nil
	case float64:
		if math.IsNaN(v) || math.IsInf(v, 0) {
			return nil, fmt.Errorf("the number %v", v)
		}
		return v, nil
	case []any:
		out := make([]any, len(v))
		for i, x := range v {
			j, err := jsonValue(x)
			if err != nil {
				return nil, err
			}
			out[i] = j
		}
		return out, nil
	case map[string]any:
		out := make(map[string]any, len(v))
		for k, x := range v {
			j, err := jsonValue(x)
			if err != nil {
				return nil, fmt.Errorf("%q: %w", k, err)
			}
			out[k] = j
		}
		return out, nil
	}
	return nil, fmt.Errorf("a %T, which JSON cannot represent", v)
}

// checkSchemas holds out's ledger to build-ledger v1's header table and
// each record's metadata to the schema the header names for it, as JSON.
// The environment record's metadata is the claimant's, of a type that may
// come from outside buildwarden-specs: it must name a schema, and is not
// validated.
func checkSchemas(out *outcome, schemas map[string]*jsonschema.Schema) []string {
	var problems []string
	h := out.ledger.Header
	if h.MetadataErr != nil {
		problems = append(problems, fmt.Sprintf("the header's metadata: %v", h.MetadataErr))
	}
	for k, v := range h.Metadata {
		switch k {
		case "hashes", "schemas":
			list, ok := v.([]any)
			if !ok || len(list) == 0 || slices.ContainsFunc(list, func(x any) bool { _, s := x.(string); return !s }) {
				problems = append(problems, fmt.Sprintf("the header's %s is not a non-empty array of text", k))
			}
		case "environment":
			m, ok := v.(map[string]any)
			if _, text := m["type"].(string); !ok || !text || len(m) != 1 {
				problems = append(problems, fmt.Sprintf("the header's environment is %v, not {\"type\": <text>}", v))
			}
		default:
			problems = append(problems, fmt.Sprintf("the header's metadata has %q, which build-ledger v1 does not name", k))
		}
	}
	env, hasEnv := out.ledger.Environment()
	for _, r := range out.ledger.Records {
		at := fmt.Sprintf("record %d (%s)", r.Index, r.Type)
		if r.SchemaIndex == ledger.NoMetadata {
			continue
		}
		if r.Schema == "" {
			problems = append(problems, fmt.Sprintf("%s: its schema index %d names no schema in the header", at, r.SchemaIndex))
			continue
		}
		if hasEnv && r.Index == env.Index {
			continue
		}
		if r.MetadataErr != nil {
			problems = append(problems, fmt.Sprintf("%s: its metadata: %v", at, r.MetadataErr))
			continue
		}
		s, ok := schemas[r.Schema]
		if !ok {
			problems = append(problems, fmt.Sprintf("%s: no schema file has the $id %s", at, r.Schema))
			continue
		}
		v, err := jsonValue(r.Metadata)
		if err != nil {
			problems = append(problems, fmt.Sprintf("%s: its metadata holds %v", at, err))
			continue
		}
		// Through JSON's own bytes, as a validator of the JSON would see it.
		b, err := json.Marshal(v)
		if err != nil {
			problems = append(problems, fmt.Sprintf("%s: its metadata as JSON: %v", at, err))
			continue
		}
		doc, err := jsonschema.UnmarshalJSON(bytes.NewReader(b))
		if err != nil {
			problems = append(problems, fmt.Sprintf("%s: its metadata as JSON: %v", at, err))
			continue
		}
		if err := s.Validate(doc); err != nil {
			problems = append(problems, fmt.Sprintf("%s: its metadata %s does not validate against %s: %v", at, b, r.Schema, err))
		}
	}
	return problems
}
