using System.Threading.Tasks;

class C
{
    void Goo()
    {
        Task<int> Test()
        {
            return Bar();
        }
    }

    Task<int> Bar() { return Task.FromResult(0); }
}