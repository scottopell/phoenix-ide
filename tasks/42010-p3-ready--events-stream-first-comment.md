Send an SSE comment as the first bytes of GET /api/product-conversations/events, right after subscribing.

iOS learns that a stream is open with the first byte of its body (URLSession.bytes does not return at the headers), and today that byte is the keep-alive 15 s later. The app therefore reads the list while the stream opens, and a deletion between that read and the subscription can show until the next list read (REQ-IOS-005). With a first comment sent at once, the app could read the list once it is subscribed, and use a shorter deadline for opening the stream.
