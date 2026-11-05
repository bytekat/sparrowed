FROM python:3.13-alpine
RUN pip install --no-cache-dir pg8000==1.31.2 redis==5.2.1
COPY app.py /app.py
EXPOSE 8080
CMD ["python", "/app.py"]
