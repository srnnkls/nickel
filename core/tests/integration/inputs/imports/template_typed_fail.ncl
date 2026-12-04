# test.type = 'error'
#
# [test.metadata]
# error = 'TypecheckError::TypeMismatch'
#
# [test.metadata.expectation]
# expected = 'Number'
# inferred = 'String'
((import "imported/template_typed.pkl" as 'Template) { name = "gens", port = "80", paths = [] } : String)
