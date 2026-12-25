using System.Threading.Tasks;

class C
{
    Task Goo() => Bar();

    Task Bar() { return Task.CompletedTask; }
}