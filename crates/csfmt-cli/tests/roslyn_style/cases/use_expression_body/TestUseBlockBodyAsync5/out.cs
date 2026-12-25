using System.Threading.Tasks;

class C
{
    void Goo()
    {
        Task Test()
        {
            return Bar();
        }
    }

    Task Bar() { return Task.CompletedTask; }
}