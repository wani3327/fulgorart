FROM python:3.12-slim
RUN pip install --no-cache-dir boto3==1.40.50 python-dotenv==1.1.1
COPY manage/*.py /app/
COPY ingest-pixiv.sh migrate-config.py pull-scripts.sh /host/
WORKDIR /app
ENTRYPOINT ["python", "-B", "/app/audit.py"]
