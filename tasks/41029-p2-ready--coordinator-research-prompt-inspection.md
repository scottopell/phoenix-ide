# Make prompt inspection match Coordinator research children

The live executor uses `build_coordinator_research_prompt` for an inline Coordinator research child without a working directory. `get_system_prompt` in `api/handlers.rs` instead falls through to the ordinary filesystem-child prompt. Depending on authority resolution, inspection may fail before rendering or return a prompt that is not the one used for the model. The ordinary child prompt now also differs deliberately from parent Explore guidance.

Reproduce using an actual Coordinator research child, then make the public system-prompt inspector share the live role selection and persona/language inputs. Verify the inspected prompt and the assembled provider request agree, including behavior for the Coordinator, ordinary children and no-directory research children. Do not infer privileges from a working-directory string.
