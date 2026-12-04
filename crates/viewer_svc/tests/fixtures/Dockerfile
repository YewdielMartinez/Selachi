# syntax=docker/dockerfile:1
FROM node:20-alpine AS build
ARG NODE_ENV=production
WORKDIR /app
COPY package*.json ./
RUN npm ci --omit=dev && npm run build

FROM nginx:1.27-alpine AS runtime
ENV PORT=8080 LOG_LEVEL="info"
LABEL org.opencontainers.image.source="https://example.com/app"
COPY --from=build /app/dist /usr/share/nginx/html
EXPOSE 8080/tcp
HEALTHCHECK --interval=30s CMD wget -qO- http://localhost:8080/ || exit 1
ENTRYPOINT ["nginx", "-g", "daemon off;"]
