-- Unprotected rawset with nil key raises a runtime error.

rawset({}, nil, 1)
