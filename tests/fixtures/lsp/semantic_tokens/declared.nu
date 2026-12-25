type ssh-target = [(user: string "@")? host: string (":" port: int)?]
extern ssh [destination: ssh-target]

ssh bob@host:22
