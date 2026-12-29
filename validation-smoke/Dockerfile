FROM alpine:3.21

RUN addgroup -S app && adduser -S app -G app
USER app

CMD ["sh", "-c", "printf 'validation-smoke-ok\\n'"]
