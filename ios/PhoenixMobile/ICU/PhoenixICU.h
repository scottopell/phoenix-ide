// The one function of the system's ICU (libicucore) that the app calls: a code
// point's bidi class, as ICU's UCharDirection.
#include <stdint.h>

int u_charDirection(int32_t c);
