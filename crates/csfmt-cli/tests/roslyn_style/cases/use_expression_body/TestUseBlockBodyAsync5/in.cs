using System.Threading.Tasks;

class C
{
    void Goo()
    {
        Task Test() => Bar();
    }

    Task Bar() { return Task.CompletedTask; }
}